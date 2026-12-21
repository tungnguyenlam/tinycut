use std::collections::HashSet;
use std::path::{Path, PathBuf};
#[cfg(any(feature = "whisper", feature = "vad-onnx"))]
use tinycut_core_domain::DomainError;
use tinycut_core_domain::{
    CutReason, CutSpan, DomainResult, EditDiff, EditType, GlossaryApplyHit, GlossaryEntry,
    MediaRef, ModelType, Transcript, TranscriptSegment, WordTiming,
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

/// Audio kept around every silence-derived jump cut (ms per side).
///
/// VAD boundaries wobble by tens of milliseconds, so cutting exactly at the detected
/// silence edges would clip the tail or lead-in of the neighbouring word; keeping this
/// much surrounding audio makes the jump cut sound natural instead of clipped.
pub const SILENCE_CUT_GUARD_MS: u64 = 120;

/// Shortest cut a silence span may produce after the guard trim (ms). A silence too
/// short to still leave a cut this long is left intact rather than cut into a sliver
/// too small to be worth the risk of touching a word.
pub const SILENCE_CUT_MIN_MS: u64 = 100;

/// Maps one detected silence span to a guard-railed [`CutSpan`]: both detected edges
/// shrink by [`SILENCE_CUT_GUARD_MS`] so neighbouring words keep their tail/lead-in
/// audio, and the span yields `None` when the trimmed silence is shorter than
/// [`SILENCE_CUT_MIN_MS`] — such silences are never cut.
pub fn guarded_silence_cut(span: &SilenceSpan) -> Option<CutSpan> {
    let start_ms = span.start_ms.saturating_add(SILENCE_CUT_GUARD_MS);
    let end_ms = span.end_ms.saturating_sub(SILENCE_CUT_GUARD_MS);
    (end_ms.saturating_sub(start_ms) >= SILENCE_CUT_MIN_MS).then_some(CutSpan {
        start_ms,
        end_ms,
        reason: CutReason::Silence,
        enabled: true,
    })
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
            spans.push(SilenceSpan {
                start_ms: start,
                end_ms,
            });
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

        let input_tensor =
            Tensor::from_array(([1_usize, CONTEXT_SAMPLES + WINDOW_SAMPLES], input_buf))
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
            spans.push(SilenceSpan {
                start_ms: start,
                end_ms,
            });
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
    let ordered_entries = ordered_glossary_entries(entries);

    let (mut result, starts_with_glossary_term, _) =
        apply_glossary_single_pass(trimmed, &ordered_entries);

    if strip_fillers {
        // Punctuation-tolerant token pass mirroring the web client's `stripFillersText`
        // (`FILLER_WORDS` / `FILLER_PHRASES`): `Um.`, `(uh)`, `ừm…` and a trailing `um`
        // all count as fillers, the `kiểu như` / `thì là` phrase pack is removed with the
        // web remover's whitespace/end lookahead, and a trailing filler hands its sentence
        // punctuation back. A cue made only of fillers keeps its text so it can never
        // vanish from the timeline.
        let stripped = strip_fillers_unicode(&result);
        if !stripped.trim().is_empty() {
            result = stripped;
        }
    }

    // Normalize whitespace, tighten stray spaces before punctuation, and capitalize the line's
    // first real letter unless the sentence starts with a case-sensitive glossary term
    // (e.g., "iPhone", "macOS").
    let collapsed = result.split_whitespace().collect::<Vec<_>>().join(" ");
    let punctuated = collapsed
        .replace(" ,", ",")
        .replace(" .", ".")
        .replace(" !", "!")
        .replace(" ?", "?");
    if starts_with_glossary_term {
        return punctuated;
    }
    capitalize_first_letter(&punctuated)
}

/// Capitalizes a line's first *real* letter, mirroring the web client's
/// `capitalizeLineText` (`apps/ui-web/src/domainExt.ts`) so the deterministic
/// offline fixer and the web preview can never disagree about a line's casing:
///
/// - leading quotes, dashes, brackets, whitespace, emoji, and symbols are
///   skipped, so `"— hello"` becomes `"— Hello"` instead of staying lowercase;
/// - a camelCase brand spelling (`iPhone`, `eBay` — a lowercase letter followed
///   by an uppercase one) is left untouched, so the fixer never rewrites
///   `"iPhone 15 pro"` into `"IPhone 15 pro"` when the Personal Glossary does
///   not list the brand;
/// - a line that already opens with a capital or a digit (`1080p footage`) is
///   returned unchanged;
/// - a non-ASCII first letter is uppercased in place with `to_uppercase`
///   (`"éclair"` → `"Éclair"`, `"đi"` → `"Đi"`; caseless scripts such as CJK
///   uppercase to themselves and come back byte-identical);
/// - a line with no letter at all is returned unchanged.
fn capitalize_first_letter(line: &str) -> String {
    for (idx, ch) in line.char_indices() {
        if ch.is_ascii_lowercase() {
            // camelCase acronym spelling (iPhone, eBay): the next character
            // being uppercase marks a brand name — leave the whole line alone.
            if line[idx + ch.len_utf8()..].starts_with(|c: char| c.is_ascii_uppercase()) {
                return line.to_string();
            }
            let mut out = String::with_capacity(line.len() + 4);
            out.push_str(&line[..idx]);
            out.push(ch.to_ascii_uppercase());
            out.push_str(&line[idx + ch.len_utf8()..]);
            return out;
        }
        if ch.is_ascii_uppercase() || ch.is_ascii_digit() {
            return line.to_string();
        }
        if ch.is_alphabetic() {
            // The line's first real letter is a non-ASCII letter: uppercase it
            // at its true position. `to_uppercase` can expand (`ß` → `SS`), so
            // extend rather than push a single char.
            let mut out = String::with_capacity(line.len() + 4);
            out.push_str(&line[..idx]);
            out.extend(ch.to_uppercase());
            out.push_str(&line[idx + ch.len_utf8()..]);
            return out;
        }
        // Quotes, dashes, brackets, whitespace, emoji, symbols: not a word start,
        // keep scanning for the first real letter.
    }
    line.to_string()
}

/// Single-word spoken fillers the deterministic fixer strips, mirroring the web client's
/// `FILLER_WORDS` (`apps/ui-web/src/domainExt.ts`). Matching is punctuation-tolerant via
/// [`filler_token_core`], so bare entries are enough: `Um.`, `(uh)` and `ừm…` all reduce
/// to their filler word.
const FILLER_WORDS: &[&str] = &["ờ", "à", "ừm", "ừ", "uh", "um", "er"];

/// Multi-word spoken filler phrases removed verbatim, mirroring the web client's
/// `FILLER_PHRASES`. A phrase is only removed when a whitespace character or the end of the
/// text follows it, so `"…kiểu như."` (punctuation glued to the phrase) is never
/// half-removed.
const FILLER_PHRASES: &[&str] = &["kiểu như", "thì là"];

/// Core of a whitespace-delimited token for filler matching: the leading/trailing characters
/// that are neither letters nor digits are dropped and the rest is lowercased, mirroring the
/// web client's `normalizeWord` + `isFillerToken`.
fn filler_token_core(tok: &str) -> Option<String> {
    let core = tok.trim_matches(|c: char| !(c.is_alphabetic() || c.is_numeric()));
    if core.is_empty() {
        return None;
    }
    Some(core.to_lowercase())
}

/// `true` when `tok` is a spoken filler word, ignoring the punctuation wrapped around it so
/// `Um.`, `(uh)` and `ừm…` all count — the exact rule the web client's `isFillerToken` uses.
fn is_filler_token(tok: &str) -> bool {
    filler_token_core(tok).is_some_and(|core| FILLER_WORDS.contains(&core.as_str()))
}

/// Removes every [`FILLER_PHRASES`] occurrence anchored by the web remover's lookahead (a
/// whitespace character or the end of the text must follow), collapsing each removal to a
/// single space the token pass re-joins. Case-insensitive and Unicode-aware: comparison
/// lowercases each character on both sides, so multi-char lowercase expansions in the
/// haystack never match a phrase character.
fn strip_filler_phrases(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let phrases: Vec<Vec<char>> = FILLER_PHRASES
        .iter()
        .map(|p| p.chars().flat_map(|c| c.to_lowercase()).collect())
        .collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let mut matched_phrase = false;
        for phrase in &phrases {
            let plen = phrase.len();
            if i + plen > chars.len() {
                continue;
            }
            let matches =
                (0..plen).all(|k| chars[i + k].to_lowercase().eq(phrase[k].to_lowercase()));
            let boundary_ok = i + plen == chars.len() || chars[i + plen].is_whitespace();
            if matches && boundary_ok {
                out.push(' ');
                i += plen;
                matched_phrase = true;
                break;
            }
        }
        if !matched_phrase {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// Removes every filler word and phrase from one line, mirroring the web client's
/// `stripFillersText`: multi-word [`FILLER_PHRASES`] first, then every whitespace-delimited
/// token whose [`filler_token_core`] is a [`FILLER_WORDS`] entry. A trailing filler hands its
/// sentence-ending punctuation (`.`, `!`, `?`, `…`) back to the line, and the comma that
/// dangles in front of it is dropped (`"We shipped it, um."` → `"We shipped it."`).
///
/// Returns an empty string when nothing but fillers remained — the caller then keeps the cue's
/// text so a line made only of fillers never vanishes from the timeline, exactly like the web
/// client's `planFillerCleanup`.
fn strip_fillers_unicode(text: &str) -> String {
    let phrase_free = strip_filler_phrases(text);
    let raw_tokens: Vec<&str> = phrase_free.split_whitespace().collect();
    let kept: Vec<&str> = raw_tokens
        .iter()
        .copied()
        .filter(|tok| !is_filler_token(tok))
        .collect();
    if kept.is_empty() {
        return String::new();
    }
    // A cue ending in a filler ("We shipped it, um.") would lose the full stop that rode
    // along on the removed token, so hand it back to the line.
    let last = raw_tokens[raw_tokens.len() - 1];
    let tail: String = if is_filler_token(last) {
        last.chars()
            .rev()
            .take_while(|c| matches!(c, '.' | '!' | '?' | '…'))
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    } else {
        String::new()
    };
    let mut body = kept.join(" ");
    if !tail.is_empty() {
        // Drop the comma/semicolon/colon dangling in front of the handed-back tail.
        while body.ends_with(',') || body.ends_with(';') || body.ends_with(':') {
            body.pop();
        }
        body.push_str(&tail);
    }
    body
}

/// Orders glossary entries the way [`apply_glossary_and_cleanup`] applies them:
/// entries with a non-empty spoken variant only, longest variant first, so the
/// single-pass substitution always lets a longer term win over a shorter
/// substring of itself. Shared by the applier and [`glossary_apply_report`] so
/// the two can never disagree about which entry matches where.
fn ordered_glossary_entries(entries: &[GlossaryEntry]) -> Vec<&GlossaryEntry> {
    let mut ordered: Vec<&GlossaryEntry> = entries
        .iter()
        .filter(|e| !e.spoken_variant.trim().is_empty())
        .collect();
    ordered.sort_by(|a, b| {
        b.spoken_variant
            .trim()
            .chars()
            .count()
            .cmp(&a.spoken_variant.trim().chars().count())
    });
    ordered
}

/// Reports which Personal Glossary terms [`apply_glossary_and_cleanup`] would
/// rewrite in `text`, and how many times each one matched. The counts come from
/// the same span-locked single pass the applier runs, so the report can never
/// claim a term the cleanup would not actually change (or miss one it would).
/// Terms are ordered by match count (most rewritten first), then by spoken
/// variant for determinism.
pub fn glossary_apply_report(text: &str, entries: &[GlossaryEntry]) -> Vec<GlossaryApplyHit> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let ordered = ordered_glossary_entries(entries);
    if ordered.is_empty() {
        return Vec::new();
    }
    let (_, _, counts) = apply_glossary_single_pass(trimmed, &ordered);
    let mut hits: Vec<GlossaryApplyHit> = Vec::new();
    for (entry, count) in ordered.iter().zip(&counts) {
        if *count == 0 {
            continue;
        }
        let spoken = entry.spoken_variant.trim().to_string();
        match hits
            .iter_mut()
            .find(|h| h.spoken_variant == spoken && h.preferred_term == entry.preferred_term)
        {
            Some(existing) => existing.hits += count,
            None => hits.push(GlossaryApplyHit {
                spoken_variant: spoken,
                preferred_term: entry.preferred_term.clone(),
                hits: *count,
            }),
        }
    }
    hits.sort_by(|a, b| {
        b.hits
            .cmp(&a.hits)
            .then_with(|| a.spoken_variant.cmp(&b.spoken_variant))
    });
    hits
}

/// Aggregates [`glossary_apply_report`] across every non-empty segment of a
/// transcript into one row per glossary term, so a UI toast can say which terms
/// a whole-document cleanup actually applied. Same ordering as the per-text
/// report: most rewritten first, then spoken variant.
pub fn glossary_apply_report_for_transcript(
    transcript: &Transcript,
    entries: &[GlossaryEntry],
) -> Vec<GlossaryApplyHit> {
    let mut merged: Vec<GlossaryApplyHit> = Vec::new();
    for seg in &transcript.segments {
        if seg.text.trim().is_empty() {
            continue;
        }
        for hit in glossary_apply_report(&seg.text, entries) {
            match merged.iter_mut().find(|h| {
                h.spoken_variant == hit.spoken_variant && h.preferred_term == hit.preferred_term
            }) {
                Some(existing) => existing.hits += hit.hits,
                None => merged.push(hit),
            }
        }
    }
    merged.sort_by(|a, b| {
        b.hits
            .cmp(&a.hits)
            .then_with(|| a.spoken_variant.cmp(&b.spoken_variant))
    });
    merged
}

fn apply_glossary_single_pass(
    haystack: &str,
    ordered_entries: &[&GlossaryEntry],
) -> (String, bool, Vec<usize>) {
    let mut counts = vec![0_usize; ordered_entries.len()];
    if ordered_entries.is_empty() {
        return (haystack.to_string(), false, counts);
    }

    let prepared: Vec<(usize, Vec<char>, &str, bool, bool)> = ordered_entries
        .iter()
        .enumerate()
        .filter_map(|(entry_idx, e)| {
            let needle = e.spoken_variant.trim();
            let needle_lower: Vec<char> = needle.chars().flat_map(|c| c.to_lowercase()).collect();
            if needle_lower.is_empty() {
                return None;
            }
            let check_leading = needle.chars().next().is_some_and(is_word_char);
            let check_trailing = needle.chars().last().is_some_and(is_word_char);
            Some((
                entry_idx,
                needle_lower,
                e.preferred_term.as_str(),
                check_leading,
                check_trailing,
            ))
        })
        .collect();

    if prepared.is_empty() {
        return (haystack.to_string(), false, counts);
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
        let mut matched: Option<(usize, usize, usize, usize, &str)> = None;
        for (entry_idx, needle_lower, replacement, check_leading, check_trailing) in &prepared {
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
                matched = Some((*entry_idx, nlen, match_start, match_end, *replacement));
                break;
            }
        }

        if let Some((entry_idx, nlen, match_start, match_end, replacement)) = matched {
            counts[entry_idx] += 1;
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
        return (haystack.to_string(), false, counts);
    }
    out.push_str(&haystack[last_byte..]);
    (out, starts_with_glossary, counts)
}

/// Builds the Qwen2.5 ChatML prompt for English-first & multilingual subtitle cleanup.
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
         You are a concise video subtitle editor (English-first, multilingual-aware). \
         Fix punctuation, capitalization, speech fillers (uh, um, er, ờ, à, ừm, kiểu như), and tech/brand names while preserving the exact meaning. \
         Output ONLY the cleaned subtitle line with no commentary or quotes.{glossary_block}<|im_end|>\n\
         <|im_start|>user\n{raw_text}<|im_end|>\n\
         <|im_start|>assistant\n"
    )
}

/// Computes an `EditDiff` when a creator edits a subtitle segment (for opt-in telemetry).
///
/// Stamps the row with the current Unix time, in seconds. The stamp is taken **here**, at the
/// moment the edit is computed, because that is the instant the correction happened — and a row
/// that sits in an offline queue keeps that stamp all the way to the server, so a backend can date
/// the correction rather than the sync. Downstream callers must carry the stamp forward instead of
/// rebuilding the row: a queue rebuilt at flush time with a fresh stamp would date every row by the
/// moment of the flush, which is exactly the defect the field exists to remove.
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
        created_at_unix: now_unix_secs(),
    })
}

/// The current Unix time in seconds, falling back to `0` on a device clock set before 1970.
///
/// A clock read must never turn an edit into a `panic`, and `0` is the contract's *unstamped*
/// marker — a row the server dates at ingest rather than one it refuses. `tinycut-core-domain` stays
/// free of a time source by design, so every producer reads the clock itself and hands the value
/// over; this is that read.
fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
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
            locale: "en-US".into(),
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
            locale: "en-US".into(),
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
    /// Every silence span becomes a *guarded* cut via [`guarded_silence_cut`]: the detected
    /// edges shrink by [`SILENCE_CUT_GUARD_MS`] on each side so a jumpy VAD boundary never
    /// clips the tail or lead-in of the neighbouring word, and a silence too short to survive
    /// that trim is left intact instead of cut into a clip too small to be worth the risk.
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
            return Ok(silences.iter().filter_map(guarded_silence_cut).collect());
        }

        if media.duration_ms <= 2_000 {
            return Ok(Vec::new());
        }

        let span_len = threshold_ms.max(450);
        let mut synthetic = Vec::new();

        let s1_start = (media.duration_ms * 30) / 100;
        let s1_end = s1_start.saturating_add(span_len);
        if s1_end < media.duration_ms
            && let Some(cut) = guarded_silence_cut(&SilenceSpan {
                start_ms: s1_start,
                end_ms: s1_end,
            })
        {
            synthetic.push(cut);
        }

        let s2_start = (media.duration_ms * 65) / 100;
        let s2_end = s2_start.saturating_add(span_len);
        if s2_start > s1_end
            && s2_end < media.duration_ms
            && let Some(cut) = guarded_silence_cut(&SilenceSpan {
                start_ms: s2_start,
                end_ms: s2_end,
            })
        {
            synthetic.push(cut);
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

    /// Transcribes already-extracted 16 kHz mono PCM with the local Whisper model, producing
    /// subtitle-sized lines with word timings snapped to detected speech.
    #[cfg(feature = "whisper")]
    pub fn transcribe_pcm_blocking(
        &self,
        pcm_16k: &[f32],
        glossary: &[String],
    ) -> DomainResult<Transcript> {
        let model_path = self
            .whisper_model_path
            .as_ref()
            .filter(|p| p.exists())
            .ok_or_else(|| DomainError::Inference("Whisper model is not installed".into()))?;
        self.transcribe_with_whisper_rs(pcm_16k, model_path, &build_glossary_prompt(glossary))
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

        let lang = self
            .locale
            .trim()
            .split(['-', '_'])
            .next()
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let lang = lang.as_deref().unwrap_or("vi");
        let make_params = || {
            let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
            params.set_language(Some(lang));
            // Per-token timestamps drive word timings and subtitle-sized line splitting.
            params.set_token_timestamps(true);
            params.set_print_progress(false);
            params.set_print_realtime(false);
            if !prompt.is_empty() {
                params.set_initial_prompt(prompt);
            }
            params
        };

        let audio_end_ms = (pcm_16k.len() as u64 * 1000) / 16_000;
        let silences = self.detect_silences(pcm_16k, 250);
        // Decode each VAD speech chunk on its own: Whisper's timestamps drift badly across
        // non-speech (music, traffic), so offsetting per chunk keeps lines on the real speech.
        let chunks = speech_chunks_for_asr(&silences, audio_end_ms);
        let token_eot = ctx.token_eot();
        let mut words: Vec<WordTiming> = Vec::new();
        let mut fallback_segments: Vec<TranscriptSegment> = Vec::new();

        for (chunk_start, chunk_end) in chunks {
            let lo = ((chunk_start * 16) as usize).min(pcm_16k.len());
            let hi = ((chunk_end * 16) as usize).clamp(lo, pcm_16k.len());
            if hi <= lo {
                continue;
            }
            // whisper.cpp refuses inputs shorter than 1 s; pad short chunks with trailing silence.
            let mut audio = pcm_16k[lo..hi].to_vec();
            let real_chunk_end_ms = chunk_start + (audio.len() as u64 * 1000) / 16_000;
            if audio.len() < 17_600 {
                audio.resize(17_600, 0.0);
            }
            // Whisper hallucinates YouTube boilerplate ("Thank you for watching.", "Subtitles
            // by Amara.org") on non-speech, including the silent tail it just padded the chunk
            // with — fold that tail into the detected silences so the segment filter can see it.
            let mut non_speech = silences.clone();
            if real_chunk_end_ms < chunk_end {
                non_speech.push(SilenceSpan {
                    start_ms: real_chunk_end_ms,
                    end_ms: chunk_end,
                });
            }
            state
                .full(make_params(), &audio)
                .map_err(|e| DomainError::Inference(format!("whisper inference failed: {e}")))?;

            let mut prev_text = String::new();
            for i in 0..state.full_n_segments() {
                let Some(seg) = state.get_segment(i) else {
                    continue;
                };
                // Greedy decoding can loop on the same line; drop verbatim repeats in a chunk.
                let seg_text = seg
                    .to_str_lossy()
                    .map(|t| t.trim().to_lowercase())
                    .unwrap_or_default();
                if !seg_text.is_empty() && seg_text == prev_text {
                    continue;
                }
                prev_text = seg_text.clone();
                // Whisper timestamps are in 10 ms units, relative to the chunk start.
                let seg_start =
                    (chunk_start + (seg.start_timestamp().max(0) as u64) * 10).min(chunk_end);
                let seg_end = (chunk_start + (seg.end_timestamp().max(0) as u64) * 10)
                    .clamp(seg_start, chunk_end);
                if is_hallucinated_asr_segment(&seg_text, seg_start, seg_end, &non_speech) {
                    continue;
                }

                let mut tokens = Vec::with_capacity(seg.n_tokens().max(0) as usize);
                for j in 0..seg.n_tokens() {
                    let Some(tok) = seg.get_token(j) else {
                        continue;
                    };
                    if tok.token_id() >= token_eot {
                        continue; // [_BEG_], timestamps and other special tokens
                    }
                    let Ok(bytes) = tok.to_bytes() else {
                        continue;
                    };
                    let data = tok.token_data();
                    let t0 = (chunk_start + (data.t0.max(0) as u64) * 10).clamp(seg_start, seg_end);
                    let t1 = (chunk_start + (data.t1.max(0) as u64) * 10).clamp(t0, seg_end);
                    tokens.push(AsrToken {
                        bytes: bytes.to_vec(),
                        start_ms: t0,
                        end_ms: t1,
                        probability: tok.token_probability(),
                    });
                }

                let seg_words = words_from_asr_tokens(&tokens);
                if seg_words.is_empty() {
                    let text = seg
                        .to_str_lossy()
                        .map_err(|e| DomainError::Inference(format!("segment text error: {e}")))?
                        .trim()
                        .to_string();
                    if !text.is_empty() {
                        fallback_segments.push(TranscriptSegment {
                            id: Uuid::new_v4(),
                            start_ms: seg_start,
                            end_ms: seg_end.max(seg_start + 1),
                            raw_asr: text.clone(),
                            llm_draft: None,
                            text,
                            speaker: None,
                            words: vec![],
                        });
                    }
                }
                words.extend(seg_words);
            }
        }

        snap_words_to_speech(&mut words, &silences);
        let mut segments = segment_words_into_lines(&words, None);
        segments.extend(fallback_segments);
        segments.sort_by_key(|s| s.start_ms);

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

/// One decoded ASR sub-word token with its raw UTF-8 bytes and timing (milliseconds).
///
/// Raw bytes are kept (instead of a lossy string per token) because multi-byte characters such
/// as Vietnamese diacritics are frequently split across two BPE tokens.
#[derive(Debug, Clone, PartialEq)]
pub struct AsrToken {
    pub bytes: Vec<u8>,
    pub start_ms: u64,
    pub end_ms: u64,
    pub probability: f32,
}

/// Maximum characters per generated subtitle line before a new line is started.
pub const SUBTITLE_MAX_LINE_CHARS: usize = 42;
/// Maximum on-screen duration of a generated subtitle line.
pub const SUBTITLE_MAX_LINE_MS: u64 = 6_000;
/// A pause at least this long between two words always starts a new subtitle line.
pub const SUBTITLE_SPLIT_GAP_MS: u64 = 600;

/// Groups BPE tokens into [`WordTiming`]s. A token whose text starts with whitespace begins a new
/// word; punctuation and continuation tokens are glued onto the current word.
pub fn words_from_asr_tokens(tokens: &[AsrToken]) -> Vec<WordTiming> {
    struct Acc {
        bytes: Vec<u8>,
        start_ms: u64,
        end_ms: u64,
        prob_sum: f32,
        n: u32,
    }
    fn flush(acc: Option<Acc>, out: &mut Vec<WordTiming>) {
        let Some(acc) = acc else { return };
        let word = String::from_utf8_lossy(&acc.bytes).trim().to_string();
        if word.is_empty() {
            return;
        }
        out.push(WordTiming {
            word,
            start_ms: acc.start_ms,
            end_ms: acc.end_ms.max(acc.start_ms.saturating_add(1)),
            confidence: acc.prob_sum / acc.n.max(1) as f32,
        });
    }

    let mut out = Vec::new();
    let mut cur: Option<Acc> = None;
    for tok in tokens {
        if tok.bytes.is_empty() {
            continue;
        }
        let starts_word = tok.bytes[0].is_ascii_whitespace();
        let only_ws = tok.bytes.iter().all(u8::is_ascii_whitespace);
        if starts_word || cur.is_none() {
            flush(cur.take(), &mut out);
            if only_ws {
                continue;
            }
            cur = Some(Acc {
                bytes: tok.bytes.clone(),
                start_ms: tok.start_ms,
                end_ms: tok.end_ms.max(tok.start_ms),
                prob_sum: tok.probability,
                n: 1,
            });
        } else if let Some(acc) = cur.as_mut() {
            acc.bytes.extend_from_slice(&tok.bytes);
            acc.end_ms = acc.end_ms.max(tok.end_ms);
            acc.prob_sum += tok.probability;
            acc.n += 1;
        }
    }
    flush(cur, &mut out);
    out
}

/// Tightens word boundaries that bleed into detected silence so subtitles start when speech
/// actually starts. A word that lies entirely inside a silence span is left untouched (that is a
/// VAD miss, not a timing error).
pub fn snap_words_to_speech(words: &mut [WordTiming], silences: &[SilenceSpan]) {
    for w in words.iter_mut() {
        for s in silences {
            if s.end_ms <= w.start_ms || s.start_ms >= w.end_ms {
                continue;
            }
            let covers_start = s.start_ms <= w.start_ms;
            let covers_end = s.end_ms >= w.end_ms;
            if covers_start && covers_end {
                continue;
            }
            if covers_start {
                w.start_ms = s.end_ms;
            } else if covers_end {
                w.end_ms = s.start_ms;
            }
        }
        if w.end_ms <= w.start_ms {
            w.end_ms = w.start_ms.saturating_add(1);
        }
    }
}

/// Well-known Whisper hallucination lines: boilerplate the model emits on non-speech regions
/// (background music, breathing, the silent tail it pads short decode chunks with). Matched by
/// [`is_known_asr_hallucination`] case- and punctuation-insensitively against the *whole* segment
/// text, so a longer line that merely ends with one of these phrases is never dropped.
pub const KNOWN_ASR_HALLUCINATION_PHRASES: &[&str] = &[
    "thank you.",
    "thank you very much.",
    "thank you so much.",
    "thanks.",
    "thanks for watching.",
    "thanks for watching!",
    "thanks for watching everyone.",
    "thank you for watching.",
    "thank you for watching!",
    "please like and subscribe.",
    "please subscribe to my channel.",
    "please subscribe to the channel.",
    "subscribe to this channel!",
    "bye.",
    "bye bye.",
    "see you next time.",
    "you.",
    "amara.org",
    "subtitles by amara.org",
    "subtitles by amara.org community",
];

/// A segment sits this deep inside non-speech (detected silences plus any silent tail the decoder
/// padded a short chunk with) before a matching hallucination phrase is dropped. A real spoken
/// line lives in a speech region, so its coverage stays low and it survives.
pub const HALLUCINATION_SILENCE_COVERAGE: f64 = 0.6;

/// Folds case, punctuation and whitespace so "Thank you for watching!", "THANK YOU FOR
/// WATCHING" and "thank you for watching…" all normalize to the same shape.
fn normalize_hallucination_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = true;
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            out.extend(ch.to_lowercase());
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// `true` when the whole segment text is exactly one well-known Whisper hallucination line.
pub fn is_known_asr_hallucination(text: &str) -> bool {
    let normalized = normalize_hallucination_text(text);
    if normalized.is_empty() {
        return false;
    }
    KNOWN_ASR_HALLUCINATION_PHRASES
        .iter()
        .any(|phrase| normalize_hallucination_text(phrase) == normalized)
}

/// The fraction of `[start_ms, end_ms]` (in 0.0–1.0) covered by the union of `silences`.
/// Overlapping spans count once; an empty span covers nothing.
pub fn silence_coverage(start_ms: u64, end_ms: u64, silences: &[SilenceSpan]) -> f64 {
    if end_ms <= start_ms {
        return 0.0;
    }
    let total = end_ms - start_ms;
    let mut spans: Vec<(u64, u64)> = silences
        .iter()
        .filter(|s| s.end_ms > s.start_ms)
        .map(|s| (s.start_ms.max(start_ms), s.end_ms.min(end_ms)))
        .filter(|(s, e)| e > s)
        .collect();
    spans.sort_unstable();
    let mut covered = 0_u64;
    let mut cursor = start_ms;
    for (s, e) in spans {
        if e <= cursor {
            continue;
        }
        covered += e.saturating_sub(s.max(cursor));
        cursor = cursor.max(e);
    }
    covered as f64 / total as f64
}

/// Decides whether an ASR segment is a Whisper hallucination rather than speech: the segment
/// text is exactly a well-known hallucination line **and** the segment sits almost entirely in a
/// non-speech region (the caller passes the detected silences, optionally extended with the
/// silent tail Whisper pads a short decode chunk with). Real speech over a speech region keeps
/// its line even when the words happen to match a phrase.
pub fn is_hallucinated_asr_segment(
    text: &str,
    start_ms: u64,
    end_ms: u64,
    non_speech: &[SilenceSpan],
) -> bool {
    end_ms > start_ms
        && is_known_asr_hallucination(text)
        && silence_coverage(start_ms, end_ms, non_speech) >= HALLUCINATION_SILENCE_COVERAGE
}

/// Builds `(start_ms, end_ms)` ASR decode windows from VAD silences: speech runs separated by
/// short pauses are merged (up to ~25 s, below Whisper's 30 s window) and padded slightly so
/// word onsets are not clipped.
///
/// Windows are guaranteed **disjoint**: every sample of the timeline belongs to at most one
/// window, and every speech sample belongs to at least one. Whisper decodes each window on its
/// own, so an overlap would transcribe the same audio twice and emit those words twice in the
/// transcript — which is what padding both sides of a 25 s split or of an unmerged short pause
/// used to do.
pub fn speech_chunks_for_asr(silences: &[SilenceSpan], audio_end_ms: u64) -> Vec<(u64, u64)> {
    const MERGE_GAP_MS: u64 = 700;
    const MAX_CHUNK_MS: u64 = 25_000;
    const PAD_MS: u64 = 150;

    if audio_end_ms == 0 {
        return Vec::new();
    }
    let mut sorted = silences.to_vec();
    sorted.sort_by_key(|s| s.start_ms);
    let speech = invert_silences(&sorted, audio_end_ms);

    let mut chunks: Vec<(u64, u64)> = Vec::new();
    for sp in speech {
        if sp.end_ms <= sp.start_ms {
            continue;
        }
        if let Some(last) = chunks.last_mut()
            && sp.start_ms.saturating_sub(last.1) < MERGE_GAP_MS
            && sp.end_ms.saturating_sub(last.0) <= MAX_CHUNK_MS
        {
            last.1 = sp.end_ms;
            continue;
        }
        chunks.push((sp.start_ms, sp.end_ms));
    }

    // Split any single speech run that is still longer than Whisper's window.
    let mut pieces = Vec::with_capacity(chunks.len());
    for (s, e) in chunks {
        let mut cur = s;
        while e - cur > MAX_CHUNK_MS {
            pieces.push((cur, cur + MAX_CHUNK_MS));
            cur += MAX_CHUNK_MS;
        }
        pieces.push((cur, e));
    }

    // Pad each window outward into the surrounding silence, but never let two windows share a
    // sample: clamp the leading pad up to whatever the previous window already covered.
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(pieces.len());
    let mut covered_until = 0_u64;
    for (s, e) in pieces {
        let start = s.saturating_sub(PAD_MS).max(covered_until);
        // The piece is already inside the previous window's trailing pad — decoding it again
        // would only feed Whisper more silence and risk a hallucinated line.
        if start >= e {
            continue;
        }
        let end = (e + PAD_MS).min(audio_end_ms);
        out.push((start, end));
        covered_until = end;
    }
    out
}

fn ends_sentence(word: &str) -> bool {
    word.trim_end_matches(['"', '\'', ')', '”', '’'])
        .ends_with(['.', '?', '!', '…', '。', '？', '！'])
}

/// Splits a run of timed words into subtitle-sized lines: at sentence ends, at pauses of at least
/// [`SUBTITLE_SPLIT_GAP_MS`], and whenever a line would exceed [`SUBTITLE_MAX_LINE_CHARS`] or
/// [`SUBTITLE_MAX_LINE_MS`]. Each line spans exactly its first word start to last word end.
pub fn segment_words_into_lines(
    words: &[WordTiming],
    speaker: Option<&str>,
) -> Vec<TranscriptSegment> {
    let mut lines: Vec<Vec<WordTiming>> = Vec::new();
    let mut cur: Vec<WordTiming> = Vec::new();
    let mut cur_chars = 0usize;

    for w in words {
        if let Some(prev) = cur.last() {
            let gap = w.start_ms.saturating_sub(prev.end_ms);
            let next_chars = cur_chars + 1 + w.word.chars().count();
            let next_dur = w.end_ms.saturating_sub(cur[0].start_ms);
            if ends_sentence(&prev.word) || gap >= SUBTITLE_SPLIT_GAP_MS {
                lines.push(std::mem::take(&mut cur));
                cur_chars = 0;
            } else if next_chars > SUBTITLE_MAX_LINE_CHARS || next_dur > SUBTITLE_MAX_LINE_MS {
                // Prefer breaking after the last clause comma rather than mid-phrase — but
                // only when the carried remainder actually fits. Accepting a comma split
                // whose carry (plus the incoming word) still exceeds a bound would emit a
                // line over `SUBTITLE_MAX_LINE_CHARS` / `SUBTITLE_MAX_LINE_MS` with no
                // further chance to split it (most fatally when the incoming word is the
                // transcript's last), so a comma that cannot rescue the line falls back to
                // the plain split point instead.
                let comma_at = cur
                    .iter()
                    .rposition(|w| w.word.ends_with([',', ';', ':', '，']))
                    .filter(|&k| k + 1 < cur.len() && k >= 1);
                let carry_fits = comma_at.is_none_or(|k| {
                    let carry = &cur[k + 1..];
                    let carry_chars = carry.iter().map(|w| w.word.chars().count()).sum::<usize>()
                        + carry.len().saturating_sub(1);
                    let carry_dur = w.end_ms.saturating_sub(carry[0].start_ms);
                    carry_chars + 1 + w.word.chars().count() <= SUBTITLE_MAX_LINE_CHARS
                        && carry_dur <= SUBTITLE_MAX_LINE_MS
                });
                let carry = match comma_at.filter(|_| carry_fits) {
                    Some(k) => cur.split_off(k + 1),
                    None => Vec::new(),
                };
                lines.push(std::mem::replace(&mut cur, carry));
                cur_chars = cur.iter().map(|w| w.word.chars().count()).sum::<usize>()
                    + cur.len().saturating_sub(1);
            }
        }
        cur_chars += if cur.is_empty() { 0 } else { 1 } + w.word.chars().count();
        cur.push(w.clone());
    }
    if !cur.is_empty() {
        lines.push(cur);
    }

    lines
        .into_iter()
        .map(|ws| {
            let text = ws
                .iter()
                .map(|w| w.word.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let start_ms = ws[0].start_ms;
            let end_ms = ws
                .iter()
                .map(|w| w.end_ms)
                .max()
                .unwrap_or(start_ms)
                .max(start_ms.saturating_add(1));
            TranscriptSegment {
                id: Uuid::new_v4(),
                start_ms,
                end_ms,
                raw_asr: text.clone(),
                llm_draft: None,
                text,
                speaker: speaker.map(str::to_string),
                words: ws,
            }
        })
        .collect()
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

/// Largest gap between two segments that can still be one abandoned take plus its retake.
const MAX_TAKE_GAP_MS: u64 = 4_000;
/// Prefix-match ratio above which an earlier segment counts as a truncated false start of
/// the following one ("Hôm nay mình," → "Hôm nay mình review …").
const FALSE_START_PREFIX_RATIO: f32 = 0.70;

/// Longest a cue may be to count as a mid-take interruption (a filler, a cough blip, an
/// abandoned word) rather than real content: 900 ms covers "uh." blips without swallowing
/// a short sentence that happens to sit between two takes.
const INTERRUPT_MAX_MS: u64 = 900;
/// Most normalized words an interruption cue may carry. Real retakes are sentences; anything
/// up to two short words between them is an interjection, not a second take.
const INTERRUPT_MAX_TOKENS: usize = 2;

fn speakers_conflict(a: Option<&String>, b: Option<&String>) -> bool {
    match (a, b) {
        (Some(s1), Some(s2)) => {
            !s1.trim().is_empty() && !s2.trim().is_empty() && s1.trim() != s2.trim()
        }
        _ => false,
    }
}

/// True when `seg` is short and light enough (≤ 900 ms, ≤ 2 words) to be an interruption
/// *between* two takes — a filler cue, a cough blip — never real content that would break
/// a pairing across it.
fn is_short_interruption(seg: &TranscriptSegment) -> bool {
    let duration_ms = seg.end_ms.saturating_sub(seg.start_ms);
    duration_ms <= INTERRUPT_MAX_MS && normalize_tokens(&seg.text).len() <= INTERRUPT_MAX_TOKENS
}

/// Similarity verdict for one candidate take pair: `Some(())` when the earlier segment is a
/// repeated take or truncated false start of the later one.
fn repeated_take_verdict(
    prev: &TranscriptSegment,
    next: &TranscriptSegment,
    threshold: f32,
) -> Option<()> {
    // Never treat two lines from different speakers as a repeated self-take.
    if speakers_conflict(prev.speaker.as_ref(), next.speaker.as_ref()) {
        return None;
    }
    let gap_ms = next.start_ms.saturating_sub(prev.end_ms);
    if gap_ms > MAX_TAKE_GAP_MS {
        return None;
    }

    let prev_tokens = normalize_tokens(&prev.text);
    let next_tokens = normalize_tokens(&next.text);
    if prev_tokens.is_empty() || next_tokens.is_empty() {
        return None;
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

    (jaccard >= threshold || is_false_start).then_some(())
}

/// Detects repeated takes and truncated false starts in a [`Transcript`].
///
/// Two segments separated by at most 4000 ms trigger a [`CutReason::RepeatedTake`] cut on the
/// earlier segment when either:
/// - Their normalized token Jaccard similarity is `>= similarity_threshold`, or
/// - The earlier segment has at least 2 words and at least 70% of its words match the start
///   of the following segment.
///
/// A take does not have to sit directly next to its retake: when the adjacent pair fails and
/// the cue between them is a short interruption (≤ 900 ms and ≤ 2 words — a filler, a cough
/// blip, an abandoned word), the detector hops over it and pairs the take across, as long as
/// the whole span still fits the 4000 ms window and no speaker conflict appears. The flagged
/// cut is always the *earlier* (abandoned) take; the interruption cue and the retake are
/// never cut, and each segment joins at most one flagged pair.
pub fn detect_repeated_takes(transcript: &Transcript, similarity_threshold: f32) -> Vec<CutSpan> {
    let threshold = if similarity_threshold.is_finite() {
        similarity_threshold.clamp(0.0, 1.0)
    } else {
        0.65
    };

    let segments = &transcript.segments;
    let mut cuts = Vec::new();
    let mut i = 0usize;
    while i + 1 < segments.len() {
        let prev = &segments[i];
        if prev.end_ms <= prev.start_ms {
            i += 1;
            continue;
        }
        let adjacent = &segments[i + 1];
        if repeated_take_verdict(prev, adjacent, threshold).is_some() {
            cuts.push(CutSpan {
                start_ms: prev.start_ms,
                end_ms: prev.end_ms,
                reason: CutReason::RepeatedTake,
                enabled: true,
            });
            // The retake stays as the `prev` of the next candidate pair, exactly like the
            // historical adjacent-window scan.
            i += 1;
            continue;
        }

        // Retake across a short interruption: pair `prev` with the cue after it when the
        // middle cue is filler-blip-sized and speaker-compatible with both sides.
        if i + 2 < segments.len() {
            let interrupt = &segments[i + 1];
            let retake = &segments[i + 2];
            if is_short_interruption(interrupt)
                && !speakers_conflict(prev.speaker.as_ref(), interrupt.speaker.as_ref())
                && !speakers_conflict(interrupt.speaker.as_ref(), retake.speaker.as_ref())
                && repeated_take_verdict(prev, retake, threshold).is_some()
            {
                cuts.push(CutSpan {
                    start_ms: prev.start_ms,
                    end_ms: prev.end_ms,
                    reason: CutReason::RepeatedTake,
                    enabled: true,
                });
                // Skip the interruption *and* the retake: the interruption is not a take,
                // and the retake leads the next candidate pair.
                i += 2;
                continue;
            }
        }

        i += 1;
    }

    cuts
}

/// Clamps enabled, non-degenerate [`CutSpan`]s into `[0, max_duration_ms]` and returns them as
/// sorted, non-overlapping `(start_ms, end_ms)` intervals. Touching intervals (`start <= last.1`)
/// count as one run, so the exporter and every duration readout agree on what a cut list removes.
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

/// Timeline duration an enabled [`CutSpan`] list actually removes, counting a region covered by
/// two overlapping spans only once.
///
/// Summing `end_ms - start_ms` per span double-counts the overlap where a detected silence and a
/// bad take (or a hand-painted cut) cover the same milliseconds, so the Studio would advertise
/// more saved time than [`compute_keep_ranges`] really removes. Pass `duration_ms` to clamp spans
/// to the media exactly like the exporter does.
pub fn total_cut_ms(cuts: &[CutSpan], duration_ms: Option<u64>) -> u64 {
    normalize_enabled_cuts(cuts, duration_ms)
        .iter()
        .map(|&(start, end)| end - start)
        .sum()
}

/// How much **new** cut time `added` contributes on top of `existing`, i.e. the union of both
/// lists minus the union `existing` already covered. Overlapping detections therefore never
/// inflate the "seconds saved" figure shown after a detection pass.
pub fn net_new_cut_ms(existing: &[CutSpan], added: &[CutSpan], duration_ms: Option<u64>) -> u64 {
    let base = total_cut_ms(existing, duration_ms);
    let mut combined = existing.to_vec();
    combined.extend_from_slice(added);
    total_cut_ms(&combined, duration_ms).saturating_sub(base)
}

/// Provenance order used when a tidy pass folds overlapping spans into one: a cut the creator
/// painted by hand outranks an auto-detected one, because the label drives both the timeline
/// chip's reason and whether dismissing it files a false-positive correction.
fn cut_reason_rank(reason: CutReason) -> u8 {
    match reason {
        CutReason::Silence => 0,
        CutReason::RepeatedTake => 1,
        CutReason::Manual => 2,
    }
}

/// Result of [`tidy_cut_spans`]: the tidied list plus how many spans were folded away.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CutTidyReport {
    /// Sorted by `(start_ms, end_ms)`; disabled and non-overlapping spans are unchanged.
    pub spans: Vec<CutSpan>,
    /// Number of spans that disappeared into a wider merged span.
    pub collapsed: usize,
}

/// Folds every run of overlapping or touching **enabled** [`CutSpan`]s into a single span, so the
/// cut list shows one chip per region the exporter actually removes.
///
/// A merged span keeps the strongest provenance in the run — `Manual` over `RepeatedTake` over
/// `Silence` — so a hand-painted cut is never relabelled as machine-detected. Disabled spans are
/// copied through verbatim (they remove nothing, so they never join a run and stay re-armable),
/// and degenerate spans are left alone: the pass is strictly non-destructive, so `Ctrl/⌘+Z` is
/// the only way spans are lost.
pub fn tidy_cut_spans(cuts: &[CutSpan]) -> CutTidyReport {
    let mut enabled: Vec<&CutSpan> = cuts
        .iter()
        .filter(|c| c.enabled && c.end_ms > c.start_ms)
        .collect();
    enabled.sort_by_key(|c| (c.start_ms, c.end_ms));

    let mut merged: Vec<CutSpan> = Vec::with_capacity(enabled.len());
    let mut collapsed = 0_usize;
    for c in enabled {
        match merged.last_mut() {
            Some(last) if c.start_ms <= last.end_ms => {
                last.end_ms = last.end_ms.max(c.end_ms);
                if cut_reason_rank(c.reason) > cut_reason_rank(last.reason) {
                    last.reason = c.reason;
                }
                collapsed += 1;
            }
            _ => merged.push(c.clone()),
        }
    }

    let mut spans = merged;
    spans.extend(
        cuts.iter()
            .filter(|c| !c.enabled || c.end_ms <= c.start_ms)
            .cloned(),
    );
    spans.sort_by_key(|c| (c.start_ms, c.end_ms));

    CutTidyReport { spans, collapsed }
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

/// The single frame-survival rule the cut-aware video exporters share: a source frame belongs
/// to the post-cut timeline exactly when its timestamp falls inside a surviving keep range —
/// start-inclusive, end-exclusive, the same half-open span [`compute_keep_ranges`] builds and
/// the encoders trim to. Burn-in and alpha-mask exports both consult this so a frame the
/// jump-cut video drops can never be written into the overlay, and a frame the video keeps can
/// never fall out of it.
pub fn source_frame_is_kept(frame_ms: u64, keep_ranges: &[(u64, u64)]) -> bool {
    keep_ranges
        .iter()
        .any(|&(start_ms, end_ms)| frame_ms >= start_ms && frame_ms < end_ms)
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
/// `end_ms > start_ms`; a word whose compressed sliver cannot fit inside its segment's remapped
/// window (a cut-straddling word past the segment's surviving content) is dropped with the rest
/// of the removed time rather than resurfacing as a degenerate zero-length timing.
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
                if w_end <= w_start {
                    // The word's surviving sliver does not fit inside the segment's compressed
                    // window (e.g. a sub-80%-covered word that extends past the segment end):
                    // it only exists on removed frames, so it must not resurface as a
                    // zero-length `start_ms == end_ms` timing that breaks the word invariant.
                    return None;
                }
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
        let cleaned =
            apply_glossary_and_cleanup("ờ, hôm nay mình dùng cơ sơ trên mác búc", &entries, true);
        assert_eq!(cleaned, "Hôm nay mình dùng Cursor trên MacBook");
    }

    #[test]
    fn filler_cleanup_covers_english_er_without_eating_real_words() {
        // `er` is advertised by the LLM prompt and the client's "Strip speech
        // filler words (uh, um, er)" action, so the deterministic fixer has to
        // honour it too — while the word-boundary guard keeps `Super,` intact.
        let cleaned = apply_glossary_and_cleanup("Er, we shipped it. Super, right?", &[], true);
        assert_eq!(cleaned, "We shipped it. Super, right?");

        let keep = apply_glossary_and_cleanup("Er, we shipped it. Super, right?", &[], false);
        assert_eq!(keep, "Er, we shipped it. Super, right?");
    }

    #[test]
    fn filler_cleanup_is_punctuation_tolerant_like_the_web_client() {
        // `Um.` / `(uh)` / `ừm…` / a trailing `um` all count, exactly like the web
        // client's `stripFillersText` — the old comma-anchored pass only caught `um, `.
        let cleaned = apply_glossary_and_cleanup("Um. Hello there.", &[], true);
        assert_eq!(cleaned, "Hello there.");
        let cleaned = apply_glossary_and_cleanup("(uh) start recording", &[], true);
        assert_eq!(cleaned, "Start recording");
        let cleaned = apply_glossary_and_cleanup("ừm… next step", &[], true);
        assert_eq!(cleaned, "Next step");
        // A trailing filler hands its full stop back, and the dangling comma goes with it.
        let cleaned = apply_glossary_and_cleanup("We shipped it, um.", &[], true);
        assert_eq!(cleaned, "We shipped it.");
        // Mid-sentence, punctuation-free fillers are stripped too.
        let cleaned = apply_glossary_and_cleanup("we um shipped it", &[], true);
        assert_eq!(cleaned, "We shipped it");
    }

    #[test]
    fn filler_cleanup_removes_the_thi_la_phrase_but_never_half_a_phrase() {
        // `thì là` joins `kiểu như` in the web client's phrase pack; the deterministic
        // fixer used to leave it on the line.
        let cleaned = apply_glossary_and_cleanup("nó thì là ngon", &[], true);
        assert_eq!(cleaned, "Nó ngon");
        // The web remover's lookahead: punctuation glued to a phrase (`kiểu như.`) is
        // not whitespace, so the phrase is never half-removed.
        let cleaned = apply_glossary_and_cleanup("anh ấy kiểu như.", &[], true);
        assert_eq!(cleaned, "Anh ấy kiểu như.");
        // A phrase removal collapses to one space; the remaining words re-join cleanly.
        let cleaned = apply_glossary_and_cleanup("một cái kiểu như là ổn", &[], true);
        assert_eq!(cleaned, "Một cái là ổn");
    }

    #[test]
    fn a_cue_made_only_of_fillers_keeps_its_text() {
        // Mirrors `planFillerCleanup`: a cue whose only words are fillers is left intact
        // rather than emptied, so it never vanishes from the timeline. The fixer's own
        // normalisation (trim + capitalisation) still applies to the kept text.
        let cleaned = apply_glossary_and_cleanup("Um.", &[], true);
        assert_eq!(cleaned, "Um.");
        let cleaned = apply_glossary_and_cleanup("ờ, à, ", &[], true);
        assert_eq!(cleaned, "Ờ, à,");
        // ... but a cue with real words next to the filler is cleaned normally.
        let cleaned = apply_glossary_and_cleanup("Um. Real line.", &[], true);
        assert_eq!(cleaned, "Real line.");
    }

    #[test]
    fn capitalization_mirrors_the_web_clients_true_first_letter_rule() {
        // The deterministic offline fixer and the web client's `capitalizeLineText`
        // must never disagree about a line's casing. The old pass uppercased the
        // very first character of the line, so a camelCase brand opening the line
        // was rewritten (`"iPhone 15 pro"` → `"IPhone 15 pro"`) unless the
        // Personal Glossary happened to list it, and a line opening with a dash
        // or quote never got capitalized at all — both diverged from the web
        // preview the same line went through.

        // A camelCase brand survives without a glossary entry (the bug this pins).
        let brand = apply_glossary_and_cleanup("iPhone 15 um pro", &[], true);
        assert_eq!(brand, "iPhone 15 pro");
        // ... even behind leading punctuation, and a mid-line brand is never touched.
        let quoted_brand = apply_glossary_and_cleanup("\"iPhone 15 um pro", &[], true);
        assert_eq!(quoted_brand, "\"iPhone 15 pro");
        let mid_brand = apply_glossary_and_cleanup("on my eBay um listing", &[], true);
        assert_eq!(mid_brand, "On my eBay listing");

        // A plain lowercase line still gets capitalized, and a dash/quote opening
        // hands the capital to the line's true first letter.
        let plain = apply_glossary_and_cleanup("iphone 15 um pro", &[], true);
        assert_eq!(plain, "Iphone 15 pro");
        let dash = apply_glossary_and_cleanup("— hello um world", &[], true);
        assert_eq!(dash, "— Hello world");

        // Digit-first and already-capitalized lines are untouched.
        let digit = apply_glossary_and_cleanup("1080p um footage", &[], true);
        assert_eq!(digit, "1080p footage");
        let caps = apply_glossary_and_cleanup("Hello um world", &[], true);
        assert_eq!(caps, "Hello world");

        // A non-ASCII first letter is uppercased in place, and a line with no
        // letter at all comes back unchanged.
        let accented = apply_glossary_and_cleanup("đi um shopping", &[], true);
        assert_eq!(accented, "Đi shopping");
        let no_letter = apply_glossary_and_cleanup("… um …", &[], true);
        assert_eq!(no_letter, "… …");

        // A case-sensitive glossary term at position 0 still short-circuits the
        // pass entirely — "macOS" is not camelCase, so only the guard protects it.
        let entries = vec![GlossaryEntry {
            spoken_variant: "mac os".into(),
            preferred_term: "macOS".into(),
            hit_count: 1,
        }];
        let glossary_guard = apply_glossary_and_cleanup("mac os um rocks", &entries, true);
        assert_eq!(glossary_guard, "macOS rocks");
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

    fn glossary_entry(spoken: &str, preferred: &str) -> GlossaryEntry {
        GlossaryEntry {
            spoken_variant: spoken.into(),
            preferred_term: preferred.into(),
            hit_count: 0,
        }
    }

    fn transcript_with(texts: &[&str]) -> Transcript {
        Transcript {
            locale: "en-US".into(),
            asr_model_version: "whisper-test".into(),
            llm_model_version: None,
            segments: texts
                .iter()
                .enumerate()
                .map(|(i, text)| TranscriptSegment {
                    id: Uuid::new_v4(),
                    start_ms: (i as u64) * 2_000,
                    end_ms: (i as u64 + 1) * 2_000,
                    raw_asr: (*text).into(),
                    llm_draft: None,
                    text: (*text).into(),
                    speaker: None,
                    words: vec![],
                })
                .collect(),
        }
    }

    #[test]
    fn glossary_report_counts_what_the_applier_actually_rewrites() {
        let entries = vec![
            glossary_entry("curser", "Cursor"),
            glossary_entry("clawed code", "Claude Code"),
        ];

        // Repeated matches of one term aggregate into a single row with the count.
        let report = glossary_apply_report("curser and CURSER again", &entries);
        assert_eq!(report.len(), 1);
        assert_eq!(report[0].spoken_variant, "curser");
        assert_eq!(report[0].preferred_term, "Cursor");
        assert_eq!(report[0].hits, 2);

        // No match anywhere is an empty report, never a zero-count row.
        assert!(glossary_apply_report("nothing to fix here", &entries).is_empty());
        assert!(glossary_apply_report("   ", &entries).is_empty());
        assert!(glossary_apply_report("curser", &[]).is_empty());
    }

    #[test]
    fn glossary_report_never_claims_a_term_the_longest_match_wins_over() {
        let entries = vec![
            glossary_entry("mác búc", "MacBook"),
            glossary_entry("mác búc e", "MacBook Air"),
        ];

        // "mác búc e" is rewritten as MacBook Air by the span-locked single pass,
        // so only the longer term may appear in the report.
        let report = glossary_apply_report("trên mác búc e với mác búc", &entries);
        assert_eq!(report.len(), 2);
        assert_eq!(report[0].preferred_term, "MacBook");
        assert_eq!(report[0].hits, 1);
        assert_eq!(report[1].preferred_term, "MacBook Air");
        assert_eq!(report[1].hits, 1);

        // The bare shorter term alone still matches its own entry.
        let bare = glossary_apply_report("một cái mác búc", &entries);
        assert_eq!(bare.len(), 1);
        assert_eq!(bare[0].preferred_term, "MacBook");
    }

    #[test]
    fn glossary_report_over_transcript_aggregates_and_orders_by_hits() {
        let entries = vec![
            glossary_entry("curser", "Cursor"),
            glossary_entry("clawed code", "Claude Code"),
        ];
        let transcript = transcript_with(&[
            "I open the curser first",
            "then I ask clawed code",
            "and the curser answers",
            "   ",
        ]);

        let report = glossary_apply_report_for_transcript(&transcript, &entries);
        assert_eq!(report.len(), 2);
        // Most-rewritten first: curser (2) before clawed code (1).
        assert_eq!(report[0].preferred_term, "Cursor");
        assert_eq!(report[0].hits, 2);
        assert_eq!(report[1].preferred_term, "Claude Code");
        assert_eq!(report[1].hits, 1);

        // The report must agree with the applier on every term it claims.
        for hit in &report {
            let applied: usize = transcript
                .segments
                .iter()
                .map(|s| {
                    usize::from(
                        apply_glossary_and_cleanup(&s.text, &entries, false)
                            .contains(&hit.preferred_term),
                    )
                })
                .sum();
            assert!(
                applied >= 1,
                "{} claimed but never applied",
                hit.preferred_term
            );
        }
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
            assert!(
                !silences.is_empty(),
                "1s silence should be detected by Silero-VAD"
            );
        }

        let engine = LocalAudioEngine::from_model_manager(&mgr);
        assert_eq!(
            engine.whisper_model_path.as_deref(),
            Some(whisper_path.as_path())
        );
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

        let fixed = rt
            .block_on(engine.fix_subtitles_local(&raw, &glossary))
            .unwrap();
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
            // The synthetic 450 ms spans survive the guard trim as 450 - 2*GUARD ms cuts.
            assert_eq!(cut.end_ms - cut.start_ms, 450 - 2 * SILENCE_CUT_GUARD_MS);
            assert!(cut.end_ms - cut.start_ms >= SILENCE_CUT_MIN_MS);
            assert!(cut.end_ms < long_media.duration_ms);
        }
    }

    #[test]
    fn guarded_silence_cut_trims_both_edges_and_drops_too_short_spans() {
        // A wide silence keeps its interior with the guard rail held on each side.
        let cut = guarded_silence_cut(&SilenceSpan {
            start_ms: 1_000,
            end_ms: 2_000,
        })
        .expect("a 1 s silence should still yield a cut");
        assert_eq!(cut.start_ms, 1_000 + SILENCE_CUT_GUARD_MS);
        assert_eq!(cut.end_ms, 2_000 - SILENCE_CUT_GUARD_MS);
        assert!(cut.enabled);
        assert_eq!(cut.reason, CutReason::Silence);

        // Silence shorter than guard*2 + min is never cut: the trim would either
        // produce a sliver or eat into the surrounding words.
        for span in [
            SilenceSpan {
                start_ms: 1_000,
                end_ms: 1_300,
            }, // 300 ms < 340 ms
            SilenceSpan {
                start_ms: 50,
                end_ms: 150,
            }, // saturating trim collapses it
            SilenceSpan {
                start_ms: 0,
                end_ms: 0,
            },
        ] {
            assert!(guarded_silence_cut(&span).is_none());
        }

        // Exactly the minimum surviving cut is kept.
        let exactly_min = guarded_silence_cut(&SilenceSpan {
            start_ms: 0,
            end_ms: 2 * SILENCE_CUT_GUARD_MS + SILENCE_CUT_MIN_MS,
        });
        assert_eq!(
            exactly_min.map(|c| c.end_ms - c.start_ms),
            Some(SILENCE_CUT_MIN_MS)
        );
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

    /// The frame-survival rule the cut-aware burn-in and alpha-mask exporters share: start-
    /// inclusive, end-exclusive against the same half-open keep ranges `compute_keep_ranges`
    /// emits, so an overlay frame lands exactly on the frames the jump-cut encoder keeps.
    #[test]
    fn source_frame_survival_matches_the_half_open_keep_ranges() {
        let keep = vec![(0, 3_000), (6_000, 9_000)];

        assert!(source_frame_is_kept(0, &keep), "the first frame is kept");
        assert!(
            source_frame_is_kept(2_999, &keep),
            "the last millisecond of a kept span is kept"
        );
        assert!(
            !source_frame_is_kept(3_000, &keep),
            "the span's end is exclusive, exactly like the encoder trim"
        );
        assert!(
            source_frame_is_kept(6_000, &keep),
            "the next span starts kept"
        );
        assert!(
            !source_frame_is_kept(5_999, &keep),
            "cut frames never survive"
        );
        assert!(!source_frame_is_kept(9_000, &keep), "past the last span");

        assert!(
            !source_frame_is_kept(123, &[]),
            "an empty keep plan keeps nothing — the caller refuses instead of exporting"
        );
    }

    /// A 30 fps export writes a frame every ~33.33 ms; each frame's timestamp must land on the
    /// same side of a cut boundary the millisecond timeline does, or the overlay drifts across
    /// the jump.
    #[test]
    fn source_frame_survival_agrees_with_the_post_cut_frame_timestamps() {
        let keep = compute_keep_ranges(1_000, &[cut(300, 600, CutReason::Manual, true)]);
        assert_eq!(keep, vec![(0, 300), (600, 1_000)]);

        let fps = 30.0_f64;
        let frame_ms = |i: u64| ((i as f64) * 1000.0 / fps).round() as u64;

        // Frames 0..=8 cover [0, 300); frame 9 is 300 ms — inside the removed span.
        for i in 0..9 {
            assert!(source_frame_is_kept(frame_ms(i), &keep), "frame {i}");
        }
        assert!(!source_frame_is_kept(frame_ms(9), &keep), "frame 9");
        assert!(!source_frame_is_kept(frame_ms(17), &keep), "frame 17");
        // Frame 18 is 600 ms — the second kept span starts exactly there.
        for i in 18..30 {
            assert!(source_frame_is_kept(frame_ms(i), &keep), "frame {i}");
        }
    }

    fn cut(start_ms: u64, end_ms: u64, reason: CutReason, enabled: bool) -> CutSpan {
        CutSpan {
            start_ms,
            end_ms,
            reason,
            enabled,
        }
    }

    #[test]
    fn total_cut_ms_counts_an_overlap_once_like_the_exporter() {
        // Silence + repeated take + manual all cover [3000, 5500]; the exporter keeps
        // [(0, 3000), (6000, 9000)] out of 10s, so exactly 4s is really removed.
        let cuts = vec![
            cut(3_000, 4_200, CutReason::RepeatedTake, true),
            cut(4_000, 5_500, CutReason::Silence, true),
            cut(5_500, 6_000, CutReason::Manual, true),
            cut(1_000, 2_000, CutReason::Silence, false),
            cut(9_000, 12_000, CutReason::Silence, true),
        ];

        assert_eq!(total_cut_ms(&cuts, None), 6_000);
        // Clamped to the media, the 9s–12s span only removes 9s–10s.
        assert_eq!(total_cut_ms(&cuts, Some(10_000)), 4_000);
        assert_eq!(total_cut_ms(&[], Some(10_000)), 0);
        // A cut list that removes everything is reported as the whole media, not more.
        assert_eq!(
            total_cut_ms(&[cut(0, 40_000, CutReason::Manual, true)], Some(10_000)),
            10_000
        );

        // The union the exporter removes and the union this reports must always agree.
        let removed_by_export = 10_000
            - compute_keep_ranges(10_000, &cuts)
                .iter()
                .map(|&(s, e)| e - s)
                .sum::<u64>();
        assert_eq!(removed_by_export, total_cut_ms(&cuts, Some(10_000)));
    }

    #[test]
    fn net_new_cut_ms_ignores_time_already_covered_by_existing_cuts() {
        let existing = vec![cut(1_000, 5_000, CutReason::Silence, true)];

        // A bad take fully inside the existing silence adds nothing.
        let covered = vec![cut(2_000, 3_000, CutReason::RepeatedTake, true)];
        assert_eq!(net_new_cut_ms(&existing, &covered, Some(10_000)), 0);

        // A span that overhangs only contributes its new tail.
        let overhang = vec![cut(4_000, 7_000, CutReason::Silence, true)];
        assert_eq!(net_new_cut_ms(&existing, &overhang, Some(10_000)), 2_000);

        // Detection is never made worse by re-running it on the same media.
        assert_eq!(net_new_cut_ms(&existing, &existing, Some(10_000)), 0);
    }

    #[test]
    fn tidy_cut_spans_folds_overlaps_and_keeps_the_strongest_reason() {
        let report = tidy_cut_spans(&[
            cut(4_000, 5_500, CutReason::Silence, true),
            cut(3_000, 4_200, CutReason::RepeatedTake, true),
            // Touching the merged [3000, 5500] run, so it folds in too.
            cut(5_500, 6_000, CutReason::Manual, true),
            // Disjoint: untouched.
            cut(7_000, 8_000, CutReason::Silence, true),
        ]);

        assert_eq!(report.collapsed, 2);
        assert_eq!(
            report.spans,
            vec![
                // Manual outranks RepeatedTake / Silence, so the run keeps it.
                cut(3_000, 6_000, CutReason::Manual, true),
                cut(7_000, 8_000, CutReason::Silence, true),
            ]
        );
    }

    #[test]
    fn tidy_cut_spans_is_non_destructive_for_disabled_and_degenerate_spans() {
        let input = vec![
            cut(1_000, 2_000, CutReason::Silence, false),
            cut(2_500, 2_500, CutReason::Manual, true),
            cut(3_000, 5_000, CutReason::RepeatedTake, true),
            cut(4_000, 6_000, CutReason::Silence, true),
        ];
        let report = tidy_cut_spans(&input);

        // The disabled span stays re-armable and the zero-length span is not silently dropped.
        assert_eq!(report.collapsed, 1);
        assert_eq!(report.spans.len(), 3);
        assert!(
            report
                .spans
                .contains(&cut(1_000, 2_000, CutReason::Silence, false))
        );
        assert!(
            report
                .spans
                .contains(&cut(2_500, 2_500, CutReason::Manual, true))
        );
        assert!(
            report
                .spans
                .contains(&cut(3_000, 6_000, CutReason::RepeatedTake, true))
        );

        // Tidying twice is a no-op, and it never changes what the exporter removes.
        let again = tidy_cut_spans(&report.spans);
        assert_eq!(again.collapsed, 0);
        assert_eq!(again.spans, report.spans);
        assert_eq!(
            total_cut_ms(&report.spans, Some(10_000)),
            total_cut_ms(&input, Some(10_000))
        );
        assert_eq!(
            compute_keep_ranges(10_000, &report.spans),
            compute_keep_ranges(10_000, &input)
        );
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
    fn remap_drops_words_whose_surviving_sliver_cannot_fit_the_segment_window() {
        // A word straddling a cut stays under the 80% coverage drop threshold (106/134 = 79.1%)
        // but extends past the segment end, so the segment's compressed window [3159, 3255] ends
        // exactly where the word's remapped start clamps to. The old clamp chain emitted a
        // zero-length [3255, 3255] timing; it must be dropped instead so every surviving word
        // keeps `end_ms > start_ms`.
        let transcript = Transcript {
            locale: "en-US".into(),
            asr_model_version: "whisper-base-q5_1".into(),
            llm_model_version: None,
            segments: vec![TranscriptSegment {
                id: Uuid::new_v4(),
                start_ms: 3_159,
                end_ms: 3_327,
                raw_asr: "seg text".into(),
                llm_draft: None,
                text: "seg text".into(),
                speaker: None,
                words: vec![
                    WordTiming {
                        word: "kept".into(),
                        start_ms: 3_162,
                        end_ms: 3_184,
                        confidence: 0.9,
                    },
                    WordTiming {
                        word: "straddler".into(),
                        start_ms: 3_260,
                        end_ms: 3_394,
                        confidence: 0.9,
                    },
                ],
            }],
        };
        let cuts = vec![CutSpan {
            start_ms: 3_255,
            end_ms: 3_366,
            reason: CutReason::Manual,
            enabled: true,
        }];

        let remapped = remap_transcript_for_cuts(&transcript, &cuts);
        assert_eq!(remapped.segments.len(), 1);
        let seg = &remapped.segments[0];
        assert_eq!((seg.start_ms, seg.end_ms), (3_159, 3_255));
        assert_eq!(
            seg.words.len(),
            1,
            "degenerate word must be dropped: {:?}",
            seg.words
        );
        assert_eq!(seg.words[0].word, "kept");
        for w in &seg.words {
            assert!(w.end_ms > w.start_ms);
            assert!(w.start_ms >= seg.start_ms && w.end_ms <= seg.end_ms);
        }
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

    fn seg(start_ms: u64, end_ms: u64, text: &str, speaker: Option<&str>) -> TranscriptSegment {
        TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms,
            end_ms,
            raw_asr: text.into(),
            llm_draft: None,
            text: text.into(),
            speaker: speaker.map(str::to_owned),
            words: Vec::new(),
        }
    }

    #[test]
    fn detects_repeated_take_across_short_filler_interruption() {
        // Classic retake flow: abandoned take, a 400 ms "Uh." blip, then the clean retake.
        let t = Transcript {
            locale: "en-US".into(),
            asr_model_version: "test".into(),
            llm_model_version: None,
            segments: vec![
                seg(
                    0,
                    2_500,
                    "So today we are going to review the new MacBook Air camera.",
                    None,
                ),
                seg(2_600, 3_000, "Uh.", None),
                seg(
                    3_200,
                    6_000,
                    "So today we are going to review the new MacBook Air camera.",
                    None,
                ),
            ],
        };
        let cuts = detect_repeated_takes(&t, 0.65);
        assert_eq!(
            cuts,
            vec![CutSpan {
                start_ms: 0,
                end_ms: 2_500,
                reason: CutReason::RepeatedTake,
                enabled: true,
            }]
        );
    }

    #[test]
    fn no_take_hop_over_long_or_wordy_interruption() {
        let take_a = |start_ms: u64| {
            seg(
                start_ms,
                start_ms + 2_500,
                "So today we are going to review the new MacBook Air camera.",
                None,
            )
        };
        let mk = |interrupt: TranscriptSegment, retake: TranscriptSegment| Transcript {
            locale: "en-US".into(),
            asr_model_version: "test".into(),
            llm_model_version: None,
            segments: vec![take_a(0), interrupt, retake],
        };
        // Too long to be an interruption (1 400 ms > 900 ms) even though it is short-worded.
        let long_blip = mk(
            seg(2_600, 4_000, "Okay so", None),
            seg(
                4_200,
                6_700,
                "So today we are going to review the new MacBook Air camera.",
                None,
            ),
        );
        assert!(detect_repeated_takes(&long_blip, 0.65).is_empty());
        // Short enough in time, but real content (4 words > 2): never hopped over.
        let wordy = mk(
            seg(2_600, 2_900, "okay so let us begin", None),
            seg(
                3_100,
                5_600,
                "So today we are going to review the new MacBook Air camera.",
                None,
            ),
        );
        assert!(detect_repeated_takes(&wordy, 0.65).is_empty());
    }

    #[test]
    fn no_take_hop_across_a_different_speakers_interruption() {
        let t = Transcript {
            locale: "en-US".into(),
            asr_model_version: "test".into(),
            llm_model_version: None,
            segments: vec![
                seg(
                    0,
                    2_500,
                    "So today we are going to review the new MacBook Air camera.",
                    Some("Host"),
                ),
                seg(2_600, 2_900, "Right?", Some("Guest")),
                seg(
                    3_100,
                    6_000,
                    "So today we are going to review the new MacBook Air camera.",
                    Some("Host"),
                ),
            ],
        };
        // The Guest interjection breaks the hop, and no adjacent pair matches either.
        assert!(detect_repeated_takes(&t, 0.65).is_empty());
    }

    #[test]
    fn take_hop_never_double_flags_a_chained_retake() {
        // take, "uh" blip, retake, then a second retake of the same sentence: exactly the
        // abandoned takes get cut, the interruptions and kept retakes never do.
        let t = Transcript {
            locale: "en-US".into(),
            asr_model_version: "test".into(),
            llm_model_version: None,
            segments: vec![
                seg(0, 2_000, "Welcome back to the channel everyone.", None),
                seg(2_100, 2_400, "Um.", None),
                seg(2_600, 5_000, "Welcome back to the channel everyone.", None),
            ],
        };
        let cuts = detect_repeated_takes(&t, 0.65);
        assert_eq!(cuts.len(), 1);
        assert_eq!((cuts[0].start_ms, cuts[0].end_ms), (0, 2_000));
    }

    fn tok(text: &[u8], start_ms: u64, end_ms: u64) -> AsrToken {
        AsrToken {
            bytes: text.to_vec(),
            start_ms,
            end_ms,
            probability: 0.5,
        }
    }

    fn wt(word: &str, start_ms: u64, end_ms: u64) -> WordTiming {
        WordTiming {
            word: word.into(),
            start_ms,
            end_ms,
            confidence: 1.0,
        }
    }

    #[test]
    fn comma_preferred_split_never_overflows_the_char_bound() {
        // Char-bound case: the comma at k=1 ("b,") leaves a 35-char carry; the
        // trigger word (13 chars) pushes cur_chars+1+w to 49, so carry+w is a
        // 49-char line > SUBTITLE_MAX_LINE_CHARS when the carry is accepted
        // without re-checking the bound.
        let words = vec![
            wt("a,", 0, 100),
            wt("b,", 100, 200),
            wt("abcde", 300, 500),
            wt("abcde", 600, 800),
            wt("abcde", 900, 1100),
            wt("abcde", 1200, 1400),
            wt("abcde", 1500, 1700),
            wt("abcde", 1800, 2000),
            wt("unbelievable!", 2300, 2600),
        ];
        let lines = segment_words_into_lines(&words, None);
        for l in &lines {
            println!("LINE({}): {:?}", l.text.chars().count(), l.text);
        }
        assert!(lines
            .iter()
            .all(|l| l.text.chars().count() <= SUBTITLE_MAX_LINE_CHARS));
    }

    #[test]
    fn comma_preferred_split_never_overflows_the_duration_bound() {
        // Duration-bound case: carry starts at 200ms, incoming word ends at
        // 6510ms -> a 6310ms line > SUBTITLE_MAX_LINE_MS if the comma split is
        // accepted without re-checking.
        let words = vec![
            wt("So", 0, 100),
            wt("yeah,", 100, 200),
            wt("a", 200, 300),
            wt("b", 890, 990),
            wt("c", 1580, 1680),
            wt("d", 2270, 2370),
            wt("e", 2960, 3060),
            wt("f", 3650, 3750),
            wt("g", 4340, 4440),
            wt("h", 5030, 5130),
            wt("i", 5720, 5820),
            wt("j", 6410, 6510),
        ];
        let lines = segment_words_into_lines(&words, None);
        for l in &lines {
            println!(
                "DLINE({}..{}={}ms): {:?}",
                l.start_ms,
                l.end_ms,
                l.end_ms - l.start_ms,
                l.text
            );
        }
        assert!(lines
            .iter()
            .all(|l| l.end_ms.saturating_sub(l.start_ms) <= SUBTITLE_MAX_LINE_MS));
    }

    #[test]
    fn groups_asr_tokens_into_words_across_split_utf8_bytes() {
        let nam = "năm".as_bytes(); // 'ă' is two bytes; split it across tokens
        let tokens = vec![
            tok(b" M", 300, 350),
            tok("ình".as_bytes(), 350, 500),
            tok(b" n", 2_800, 2_850),
            tok(&nam[1..3], 2_850, 2_900),
            tok(&nam[3..], 2_900, 2_960),
            tok(b".", 2_960, 2_970),
            tok(b" ", 2_970, 2_970),
        ];
        let words = words_from_asr_tokens(&tokens);
        assert_eq!(words.len(), 2);
        assert_eq!(words[0].word, "Mình");
        assert_eq!((words[0].start_ms, words[0].end_ms), (300, 500));
        assert_eq!(words[1].word, "năm.");
        assert_eq!((words[1].start_ms, words[1].end_ms), (2_800, 2_970));
    }

    #[test]
    fn snaps_word_edges_out_of_silence_but_keeps_fully_covered_words() {
        let mut words = vec![
            wt("early", 0, 600),
            wt("late", 900, 1_800),
            wt("inside", 2_100, 2_200),
        ];
        let silences = [
            SilenceSpan {
                start_ms: 0,
                end_ms: 320,
            },
            SilenceSpan {
                start_ms: 1_500,
                end_ms: 2_500,
            },
        ];
        snap_words_to_speech(&mut words, &silences);
        assert_eq!((words[0].start_ms, words[0].end_ms), (320, 600));
        assert_eq!((words[1].start_ms, words[1].end_ms), (900, 1_500));
        assert_eq!((words[2].start_ms, words[2].end_ms), (2_100, 2_200));
    }

    #[test]
    fn splits_lines_on_sentences_pauses_and_length_preferring_commas() {
        let words = vec![
            wt("Hello", 0, 300),
            wt("there.", 300, 600),
            wt("Next", 700, 900),
            wt("after", 2_000, 2_200), // 1.1 s pause
            wt("aaaaaaaaaa,", 2_200, 2_400),
            wt("bbbbbbbbbb", 2_400, 2_600),
            wt("cccccccccc", 2_600, 2_800),
            wt("dddddddddd", 2_800, 3_000),
        ];
        let lines = segment_words_into_lines(&words, Some("Host"));
        let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            texts,
            vec![
                "Hello there.",
                "Next",
                "after aaaaaaaaaa,",
                "bbbbbbbbbb cccccccccc dddddddddd"
            ]
        );
        assert_eq!((lines[0].start_ms, lines[0].end_ms), (0, 600));
        assert_eq!((lines[2].start_ms, lines[2].end_ms), (2_000, 2_400));
        assert_eq!((lines[3].start_ms, lines[3].end_ms), (2_400, 3_000));
        assert_eq!(lines[3].words.len(), 3);
        assert!(lines.iter().all(|l| l.speaker.as_deref() == Some("Host")));
        for l in &lines {
            assert!(l.text.chars().count() <= SUBTITLE_MAX_LINE_CHARS);
        }
    }

    #[test]
    fn builds_padded_asr_chunks_from_vad_silences() {
        let silences = [
            SilenceSpan {
                start_ms: 0,
                end_ms: 320,
            },
            SilenceSpan {
                start_ms: 992,
                end_ms: 1_280,
            }, // short pause: merged
            SilenceSpan {
                start_ms: 11_104,
                end_ms: 22_144,
            },
        ];
        let chunks = speech_chunks_for_asr(&silences, 60_000);
        assert_eq!(chunks[0], (170, 11_254));
        // 22_144..60_000 is ~38 s of speech: split below Whisper's 30 s window.
        assert_eq!(chunks[1], (21_994, 47_294));
        // The split seam is padded once, not from both sides: the second window resumes exactly
        // where the first one's trailing pad ends instead of re-decoding 300 ms of it.
        assert_eq!(chunks[2], (47_294, 60_000));
        assert_well_formed(&chunks, &invert_silences(&silences, 60_000));
        assert!(speech_chunks_for_asr(&[], 0).is_empty());
        assert_eq!(speech_chunks_for_asr(&[], 5_000), vec![(0, 5_000)]);
    }

    #[test]
    fn asr_windows_do_not_overlap_on_an_unmerged_short_pause() {
        // A 200 ms pause is below MERGE_GAP_MS, but the span already exceeds Whisper's window so
        // the runs cannot merge. Padding both sides used to decode 24_950..25_050 twice, which
        // surfaced in the transcript as the same words repeated around the 25 s mark.
        let silences = [SilenceSpan {
            start_ms: 24_900,
            end_ms: 25_100,
        }];
        let chunks = speech_chunks_for_asr(&silences, 30_000);
        assert_eq!(chunks, vec![(0, 25_050), (25_050, 30_000)]);
        assert_well_formed(&chunks, &invert_silences(&silences, 30_000));
    }

    #[test]
    fn asr_windows_stay_disjoint_across_many_long_runs() {
        // Four 30 s speech runs separated by 500 ms pauses: each run is long enough to be split
        // at 25 s and each pause is below MERGE_GAP_MS yet unmergeable, so every seam is a place
        // where padding both sides used to decode the same audio twice.
        let mut silences = Vec::new();
        let mut cursor = 30_000_u64;
        for _ in 0..3 {
            silences.push(SilenceSpan {
                start_ms: cursor,
                end_ms: cursor + 500,
            });
            cursor += 30_500;
        }
        let audio_end = cursor;
        let chunks = speech_chunks_for_asr(&silences, audio_end);
        assert_eq!(chunks.len(), 8);
        assert_well_formed(&chunks, &invert_silences(&silences, audio_end));
    }

    /// Decode windows must be non-empty, pairwise disjoint (an overlap makes Whisper transcribe
    /// the shared audio twice), and their union must cover every speech sample (a gap drops
    /// words entirely).
    fn assert_well_formed(chunks: &[(u64, u64)], speech: &[SilenceSpan]) {
        for &w in chunks {
            assert!(w.1 > w.0, "empty decode window {w:?}");
        }
        for pair in chunks.windows(2) {
            assert!(
                pair[1].0 >= pair[0].1,
                "decode windows {:?} and {:?} overlap and would transcribe twice",
                pair[0],
                pair[1]
            );
        }
        // Windows are already sorted, so walk each speech run across them and fail on any hop
        // that leaves a stretch of speech undecoded.
        for sp in speech {
            let mut cursor = sp.start_ms;
            for &(ms, me) in chunks {
                if me <= cursor {
                    continue;
                }
                if ms > cursor {
                    panic!(
                        "speech {}..{} ms is not decoded: gap before {ms}",
                        sp.start_ms, sp.end_ms
                    );
                }
                cursor = cursor.max(me);
                if cursor >= sp.end_ms {
                    break;
                }
            }
            assert!(
                cursor >= sp.end_ms,
                "speech {}..{} ms is only decoded up to {cursor}",
                sp.start_ms,
                sp.end_ms
            );
        }
    }

    #[test]
    fn known_asr_hallucinations_match_case_and_punctuation_insensitively() {
        for text in [
            "Thank you for watching!",
            "  THANK YOU FOR WATCHING ",
            "thank you for watching…",
            "Subtitles by Amara.org Community",
            "amara.org",
            "Please subscribe to my channel.",
        ] {
            assert!(is_known_asr_hallucination(text), "{text:?}");
        }
        // Whole-segment match only: a real line that merely contains a phrase survives.
        for text in [
            "",
            "   ",
            "Thanks for watching, and see you next week with more tips.",
            "thank you very much for the amazing tutorial on TinyCut",
            "and then he said thank you",
        ] {
            assert!(!is_known_asr_hallucination(text), "{text:?}");
        }
    }

    #[test]
    fn silence_coverage_measures_union_overlap() {
        let silences = [
            SilenceSpan {
                start_ms: 100,
                end_ms: 300,
            },
            SilenceSpan {
                start_ms: 200,
                end_ms: 500,
            }, // overlaps the first
            SilenceSpan {
                start_ms: 800,
                end_ms: 900,
            },
        ];
        assert!((silence_coverage(0, 1_000, &silences) - 0.5).abs() < 1e-9);
        assert!((silence_coverage(250, 450, &silences) - 1.0).abs() < 1e-9);
        assert_eq!(silence_coverage(500, 800, &silences), 0.0);
        assert_eq!(silence_coverage(600, 600, &silences), 0.0);
        assert_eq!(silence_coverage(850, 700, &silences), 0.0); // inverted span
    }

    #[test]
    fn hallucinated_segment_requires_phrase_and_quiet_region() {
        let silences = [SilenceSpan {
            start_ms: 0,
            end_ms: 2_000,
        }];
        // Boilerplate inside a quiet region (or a padded silent tail) is dropped.
        assert!(is_hallucinated_asr_segment(
            "Thank you for watching!",
            200,
            1_800,
            &silences
        ));
        // The same words spoken over a speech region are real speech and stay.
        assert!(!is_hallucinated_asr_segment(
            "Thank you for watching!",
            200,
            1_800,
            &[]
        ));
        // A quiet segment that is not boilerplate stays too.
        assert!(!is_hallucinated_asr_segment(
            "the deploy finished",
            200,
            1_800,
            &silences
        ));
        // Half boilerplate, half speech is not dropped: coverage stays under the bound.
        let half = [SilenceSpan {
            start_ms: 0,
            end_ms: 900,
        }];
        assert!(!is_hallucinated_asr_segment(
            "Thank you for watching!",
            0,
            2_000,
            &half
        ));
    }

    // ------------------------------------------------------------------
    // Randomized invariant sweep over the Smart Auto-Cut compaction math.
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

    struct SweepCase {
        duration_ms: u64,
        transcript: Transcript,
        cuts: Vec<CutSpan>,
    }

    /// Builds one random but *well-formed* project: sorted, non-degenerate transcript
    /// segments with sorted words inside them, plus an arbitrary cut list (overlaps,
    /// disorder, spans past the media end, disabled and inverted spans included).
    fn sweep_case(seed: u64) -> SweepCase {
        let mut rng = SweepRng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let duration_ms = 20_000 + rng.below(40_000);

        let mut segments = Vec::new();
        let mut cursor = rng.below(2_000);
        let seg_count = 2 + rng.below(10);
        for _ in 0..seg_count {
            if cursor >= duration_ms {
                break;
            }
            let start = cursor;
            let len = 200 + rng.below(3_000);
            let end = (start + len).min(duration_ms);

            let mut words = Vec::new();
            let mut w_cursor = start;
            let word_count = rng.below(6);
            for w in 0..word_count {
                if w_cursor >= end {
                    break;
                }
                let w_len = 50 + rng.below(400);
                let w_start = w_cursor;
                let w_end = (w_start + w_len).min(end);
                words.push(WordTiming {
                    word: format!("w{w}"),
                    start_ms: w_start,
                    end_ms: w_end,
                    confidence: 0.9,
                });
                w_cursor = w_end;
            }

            segments.push(TranscriptSegment {
                id: Uuid::new_v4(),
                start_ms: start,
                end_ms: end,
                raw_asr: String::new(),
                llm_draft: None,
                text: String::new(),
                speaker: None,
                words,
            });
            cursor = end + rng.below(600);
        }

        let transcript = Transcript {
            locale: "en-US".into(),
            asr_model_version: "sweep".into(),
            llm_model_version: None,
            segments,
        };

        let mut cuts = Vec::new();
        let cut_count = rng.below(9);
        for _ in 0..cut_count {
            let start = rng.below(duration_ms + 2_000);
            // Past-the-end, inverted, and touching spans all show up in real projects
            // (stale detections after a trim, hand-painted spans, ASR silences).
            let end = start + 50 + rng.below(4_000);
            cuts.push(CutSpan {
                start_ms: start,
                end_ms: if rng.chance(8) { start } else { end },
                reason: match rng.below(3) {
                    0 => CutReason::Silence,
                    1 => CutReason::RepeatedTake,
                    _ => CutReason::Manual,
                },
                enabled: !rng.chance(20),
            });
        }

        SweepCase {
            duration_ms,
            transcript,
            cuts,
        }
    }

    #[test]
    fn randomized_cut_compaction_preserves_timeline_invariants() {
        for seed in 0..3_000_u64 {
            let case = sweep_case(seed);
            let kept_total_ms = case.duration_ms - total_cut_ms(&case.cuts, Some(case.duration_ms));
            let remapped = remap_transcript_for_cuts(&case.transcript, &case.cuts);

            let mut prev_start: Option<u64> = None;
            for (i, seg) in remapped.segments.iter().enumerate() {
                let ctx = format!("seed {seed} segment {i}: {seg:?}");
                assert!(
                    seg.end_ms > seg.start_ms,
                    "degenerate remapped span in {ctx}"
                );
                assert!(
                    seg.end_ms <= kept_total_ms,
                    "remapped span past the post-cut timeline in {ctx} (kept total {kept_total_ms})"
                );
                if let Some(prev) = prev_start {
                    assert!(
                        seg.start_ms > prev,
                        "remapped segments out of order or touching in {ctx}"
                    );
                }
                prev_start = Some(seg.start_ms);

                let mut prev_word_start: Option<u64> = None;
                for (j, word) in seg.words.iter().enumerate() {
                    let wctx = format!("{ctx} word {j}: {word:?}");
                    assert!(
                        word.end_ms > word.start_ms,
                        "zero-length remapped word in {wctx}"
                    );
                    assert!(
                        word.start_ms >= seg.start_ms && word.end_ms <= seg.end_ms,
                        "remapped word escapes its segment in {wctx}"
                    );
                    if let Some(prev) = prev_word_start {
                        // Non-decreasing: degenerate zero-length words can legitimately
                        // share a timestamp, and remap preserves the source order.
                        assert!(
                            word.start_ms >= prev,
                            "remapped words out of order in {wctx}"
                        );
                    }
                    prev_word_start = Some(word.start_ms);
                }
            }
        }
    }

    #[test]
    fn randomized_keep_ranges_partition_the_post_cut_timeline() {
        for seed in 0..3_000_u64 {
            let case = sweep_case(seed);
            let keep = compute_keep_ranges(case.duration_ms, &case.cuts);
            let removed = total_cut_ms(&case.cuts, Some(case.duration_ms));

            // Independent oracle: clamp, sort, and merge the enabled cuts exactly the
            // way the exporter does, then verify keep ranges and removed spans
            // partition [0, duration_ms] — alternating, touching, never overlapping.
            let mut intervals: Vec<(u64, u64)> = case
                .cuts
                .iter()
                .filter(|c| c.enabled && c.end_ms > c.start_ms)
                .map(|c| {
                    (
                        c.start_ms.min(case.duration_ms),
                        c.end_ms.min(case.duration_ms),
                    )
                })
                .filter(|&(s, e)| e > s)
                .collect();
            intervals.sort_unstable();
            let mut removed_spans: Vec<(u64, u64)> = Vec::new();
            for (s, e) in intervals {
                if let Some(last) = removed_spans.last_mut()
                    && s <= last.1
                {
                    last.1 = last.1.max(e);
                } else {
                    removed_spans.push((s, e));
                }
            }

            let kept: u64 = keep.iter().map(|&(s, e)| e - s).sum();
            let removed_sum: u64 = removed_spans.iter().map(|&(s, e)| e - s).sum();
            assert_eq!(
                kept + removed_sum,
                case.duration_ms,
                "seed {seed}: kept {kept} + removed {removed_sum} != duration {}",
                case.duration_ms
            );
            assert_eq!(
                removed_sum, removed,
                "seed {seed}: oracle and total_cut_ms disagree"
            );

            let mut spans = keep.clone();
            spans.extend(removed_spans.iter().copied());
            spans.sort_unstable();
            let mut cursor = 0_u64;
            for (s, e) in spans {
                assert!(
                    s >= cursor,
                    "seed {seed}: keep/removed spans overlap at ({s}, {e})"
                );
                assert_eq!(
                    s, cursor,
                    "seed {seed}: gap before ({s}, {e}) — the keep plan leaks or drops time"
                );
                assert!(e > s, "seed {seed}: empty span ({s}, {e})");
                cursor = e;
            }
            assert_eq!(
                cursor, case.duration_ms,
                "seed {seed}: keep plan does not reach the media end"
            );

            // Every frame the encoders keep must agree with the millisecond plan, at
            // every supported export frame rate.
            for fps in [24.0_f64, 29.97, 30.0, 60.0] {
                let mut frame = 0_u64;
                let mut kept_frames = 0_u64;
                loop {
                    let frame_ms = (frame as f64 * 1000.0 / fps).round() as u64;
                    // A duration that is not a whole multiple of the frame period has a
                    // final partial frame past the timeline end; the keep plan (like the
                    // exporters) only speaks about frames inside [0, duration_ms).
                    if frame_ms >= case.duration_ms {
                        break;
                    }
                    let inside_a_cut = removed_spans
                        .iter()
                        .any(|&(s, e)| frame_ms >= s && frame_ms < e);
                    if source_frame_is_kept(frame_ms, &keep) {
                        kept_frames += 1;
                        assert!(
                            !inside_a_cut,
                            "seed {seed} @ {fps}fps: kept frame {frame_ms} inside a cut"
                        );
                    } else {
                        assert!(
                            inside_a_cut,
                            "seed {seed} @ {fps}fps: dropped frame {frame_ms} outside every cut"
                        );
                    }
                    frame += 1;
                }
                let expected = case.duration_ms.saturating_sub(removed) as f64 * fps / 1000.0;
                // Each keep range contributes at most one frame of boundary rounding
                // (start and end each round independently), plus one for the ceil'd
                // total frame count.
                let tolerance = keep.len() as f64 + 2.0;
                assert!(
                    (kept_frames as f64 - expected).abs() <= tolerance,
                    "seed {seed} @ {fps}fps: kept {kept_frames} frames vs expected ~{expected}"
                );
            }
        }
    }
}
