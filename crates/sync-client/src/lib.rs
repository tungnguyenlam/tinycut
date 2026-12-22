#[cfg(feature = "cloud-boost")]
use async_trait::async_trait;
#[cfg(feature = "cloud-boost")]
use futures_util::StreamExt;
#[cfg(any(feature = "cloud-boost", feature = "telemetry"))]
use std::time::Duration;
#[cfg(any(feature = "cloud-boost", feature = "telemetry"))]
use tinycut_core_domain::{ANONYMOUS_CLIENT_ID_HEADER, DomainError, DomainResult};
// Ungated: `ServerRejection` decodes the shared envelope in every build, including an
// air-gapped `--no-default-features` one.
#[cfg(feature = "telemetry")]
use serde::Serialize;
use tinycut_core_domain::ApiErrorEnvelope;
#[cfg(feature = "cloud-boost")]
use tinycut_core_domain::{
    CloudBoostJobCancellation, CloudBoostJobResult, CloudBoostJobState, CloudBoostJobStatus,
    CloudBoostTaskKind, CreateCloudBoostJobRequest, CreateCloudBoostJobResponse, InferenceBackend,
    JobProgressEvent, MAX_GLOSSARY_TERM_CHARS, MAX_GLOSSARY_TERMS, MAX_MEDIA_DURATION_MS,
    MAX_PROXY_BYTES, MAX_SPATIAL_PADDING_RATIO, MAX_TEMPORAL_PADDING_FRAMES, MediaRef,
    ModelManifestResponse, RedactionTrack, ShieldConfig, ShieldConfigViolation, Transcript, Uuid,
    cloud_boost_result_path, shield_config_detects_nothing, shield_config_violation,
};
#[cfg(feature = "telemetry")]
use tinycut_core_domain::{
    EditDiff, LabelCorrectionTelemetryBatch, MAX_CORRECTIONS_PER_BATCH, MAX_REQUEST_BODY_BYTES,
    TelemetryErasureResponse, TelemetryFieldViolation, TelemetryIngestReceipt,
    TextDiffTelemetryBatch, VisionHardNegativeRequest, VisionHardNegativeUploadResponse,
    audio_clip_ref_violation, label_correction_metadata_violations,
    label_correction_unsendable_rows, telemetry_stamp_violation, telemetry_text_within_bound,
    telemetry_timestamp_within_bound, text_diff_metadata_violations, text_diff_unsendable_rows,
    vision_hard_negative_metadata_violations,
};
// `fetch_model_manifest` (the OTA catalog fetch) lives in the cloud-boost-gated
// `CloudBoostBackend` impl, so this import must stay available under that feature;
// gating it on `telemetry` alone broke
// `cargo check -p tinycut-sync-client --no-default-features --features cloud-boost`.
#[cfg(feature = "cloud-boost")]
use tinycut_core_domain::validate_model_manifest;
use tinycut_core_domain::{LabelCorrectionFeedback, Project};
#[cfg(any(feature = "cloud-boost", feature = "telemetry"))]
use tinycut_core_domain::{PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER, ServerVersionInfo};
#[cfg(feature = "cloud-boost")]
use tinycut_media_engine::{AudioProxySpec, FfmpegMediaExtractor, MediaExtractor, VideoProxySpec};

/// Environment variable used to override the Cloud Boost / telemetry API endpoint
/// (e.g. `http://127.0.0.1:8080` when co-developing with a local control-plane server).
pub const API_BASE_URL_ENV: &str = "TINYCUT_API_BASE_URL";

// Re-exported from the shared wire contract: the crop privacy bound is a property of
// `VisionHardNegativeRequest` itself, so this crate, the control-plane validator, and the GPU worker
// all source it from `tinycut_core_domain::MAX_HARD_NEGATIVE_CROP_PX` and cannot drift apart.
pub use tinycut_core_domain::MAX_HARD_NEGATIVE_CROP_PX;
// Re-exported alongside it: the per-row telemetry bounds are part of the same published contract,
// and a caller sizing an offline queue against `QuarantineReason` needs the numbers the reasons
// come from without taking its own dependency on `tinycut-core-domain`.
pub use tinycut_core_domain::{CLOCK_SKEW_TOLERANCE_SECS, MAX_TELEMETRY_TEXT_CHARS};
// Re-exported alongside it: the anonymous identity bound is the same kind of published contract
// property. The control plane enforces exactly `anonymous_client_id_violation`, and a caller
// holding a locally-persisted id needs the rule — and the stable violation identifiers — to
// explain or regenerate a corrupted id before presenting it, without taking its own dependency
// on `tinycut-core-domain`.
pub use tinycut_core_domain::anonymous_client_id_violation;
pub use tinycut_core_domain::{AnonymousClientIdViolation, MAX_ANONYMOUS_CLIENT_ID_CHARS};
// Re-exported alongside it: the Cloud Boost handshake's published floor rule is the same kind of
// property. A caller assembling a `CreateCloudBoostJobRequest` by hand — or replaying a stored one
// from a queue — needs the rule, and the stable violation identifiers, to tell "this handshake has
// an empty field" from "this backend is misbehaving" without taking its own dependency on
// `tinycut-core-domain`.
pub use tinycut_core_domain::cloud_boost_request_violation;
pub use tinycut_core_domain::{CloudBoostRequestViolation, cloud_boost_request_within_bound};

/// On-device PII scrubber run BEFORE any opt-in text diff leaves the device.
/// Redacts emails, URLs, credential-bearing connection strings (`scheme://user:pass@host`),
/// API key/token prefixes (OpenAI/Anthropic-style `sk-...`, Stripe `sk_live_`/`rk_live_`/
/// `pk_live_`, GitHub `ghp_`/`gho_`/`ghu_`/`ghs_`/`ghr_`/`github_pat_`, Google `AIza`,
/// AWS `AKIA`, Slack `xox*`/`xapp-`, Hugging Face `hf_`), PEM
/// private-key blocks, compact JWTs, plaintext credential assignments (`password=…`,
/// `api_key: …`), and long numeric sequences — including spaced phone numbers (`0901 234 567`),
/// bank/card numbers, and 12-digit IDs (CCCD), plus numbers dictated digit by digit
/// (`zero nine one two triple four …`, `double oh`) and email addresses read word by word
/// (`john dot doe at gmail dot com`, underscore-joined variants) the way ASR transcribes them.
///
/// These categories mirror the screen-recording PII classifier in `tinycut-vision-shield`, so a
/// secret shown on screen and the same secret typed into a subtitle are scrubbed identically.
pub fn scrub_pii(input: &str) -> String {
    // Private-key bodies are multi-line base64, which whitespace tokenization would otherwise
    // scatter onto one line and lose the `BEGIN`/`END` markers, so they are collapsed first.
    // Underscore-joined spoken email runs (`john_doe_at_gmail_dot_com`) are split onto word
    // boundaries so the spoken-email scan sees the same tokens the detector normalizes.
    let armored = normalize_spoken_email_underscores(&redact_armored_private_keys(input));
    let tokens: Vec<&str> = armored.split_whitespace().collect();
    let mut out: Vec<String> = Vec::with_capacity(tokens.len());
    let mut i = 0;

    while i < tokens.len() {
        // `password: hunter2` and `password = hunter2` arrive as several whitespace tokens, so the
        // label and its value are paired here before either half is scrubbed on its own.
        let next_token = tokens.get(i + 1).copied();
        if let Some(key) = credential_label_token(tokens[i], next_token) {
            let mut value_at = i + 1;
            if tokens.get(value_at) == Some(&"=") {
                value_at += 1;
            }
            if let Some(value) = tokens.get(value_at)
                && is_plaintext_credential_value(value)
            {
                out.push(format!("{key}=[REDACTED_KEY]"));
                i = value_at + 1;
                continue;
            }
        }

        // Collapse an email address read word by word ("john dot doe at gmail dot com", or the
        // underscore-joined run some ASR engines emit) into one marker, mirroring the spoken-email
        // detector so a read-aloud address cannot ride through the scrubber as ordinary prose.
        if let Some(end) = scan_spoken_email_run(&tokens, i) {
            out.push("[REDACTED_EMAIL]".into());
            i = end;
            continue;
        }

        // Collapse a spoken digit-by-digit dictation ("zero nine one two triple four …", "double
        // oh") into the identifier it dictates, mirroring the client-side detection so a read-aloud
        // number cannot ride through the scrubber as ordinary prose.
        if let Some((end, _)) = scan_spoken_digit_run(&tokens, i) {
            out.push("[REDACTED_NUMBER]".into());
            i = end;
            continue;
        }

        // Detect multi-token spaced phone / credit card / ID numbers (e.g. "0901 234 567" or "+84 90 123 4567").
        if is_numeric_sequence_token(tokens[i]) {
            let mut j = i;
            let mut total_digits = 0usize;
            while j < tokens.len() && is_numeric_sequence_token(tokens[j]) {
                total_digits += tokens[j].chars().filter(|c| c.is_ascii_digit()).count();
                j += 1;
            }
            if total_digits >= 9 {
                out.push("[REDACTED_NUMBER]".into());
                i = j;
                continue;
            }
        }

        out.push(scrub_token(tokens[i]));
        i += 1;
    }

    out.join(" ")
}

fn trim_token_delimiters(token: &str) -> &str {
    token.trim_matches(|c: char| {
        matches!(
            c,
            ',' | '.'
                | ';'
                | ':'
                | ')'
                | '('
                | '"'
                | '\''
                | '`'
                | '<'
                | '>'
                | '['
                | ']'
                | '{'
                | '}'
                | '!'
                | '?'
        )
    })
}

/// Single spoken digits, including the "oh" / "o" readings ASR transcribes for zero in phone and
/// card dictation. "ten" is deliberately absent: it is not a single digit, so it always breaks a
/// dictation run. Mirrors the client-side detector's `SPOKEN_DIGIT_WORDS`.
const SPOKEN_DIGIT_WORDS: [(&str, u8); 12] = [
    ("zero", 0),
    ("oh", 0),
    ("o", 0),
    ("one", 1),
    ("two", 2),
    ("three", 3),
    ("four", 4),
    ("five", 5),
    ("six", 6),
    ("seven", 7),
    ("eight", 8),
    ("nine", 9),
];

/// "double nine" → 99, "triple four" → 444, the way people dictate numbers.
const SPOKEN_DIGIT_REPETITIONS: [(&str, usize); 2] = [("double", 2), ("triple", 3)];

/// Words that may sit inside a dictation run without breaking it: written separators spoken
/// aloud, or a spoken "pause" a reader drops in while dictating a long number. Mirrors the
/// client-side detector's `SPOKEN_RUN_SEPARATORS`, so a dictation the detector flags as PII can
/// never ride through the scrubber as ordinary prose.
const SPOKEN_RUN_SEPARATORS: [&str; 4] = ["dash", "hyphen", "separator", "pause"];

/// Minimum collapsed length before a spoken-digit run counts as an identifier.
const SPOKEN_DIGIT_RUN_MIN_DIGITS: usize = 9;

/// Scans a run of spoken digit words starting at `tokens[start]` — "zero nine one two triple
/// four …", "double oh", "plus one four one five …" — and returns the index just past the run
/// plus the number of digits it collapses to. A leading "plus" marks an international dial-in;
/// "double"/"triple" repeat the next digit; a spoken separator does not break the run. Only
/// runs of at least [`SPOKEN_DIGIT_RUN_MIN_DIGITS`] collapsed digits count, so ordinary
/// sentences like "I counted one two three items" are never consumed. Tokens are matched
/// delimiter-trimmed and case-insensitively.
fn scan_spoken_digit_run(tokens: &[&str], start: usize) -> Option<(usize, usize)> {
    let digit_of = |token: &str| -> Option<u8> {
        let trimmed = trim_token_delimiters(token);
        SPOKEN_DIGIT_WORDS
            .iter()
            .find(|(word, _)| trimmed.eq_ignore_ascii_case(word))
            .map(|(_, digit)| *digit)
    };
    let repetition_of = |token: &str| -> Option<usize> {
        let trimmed = trim_token_delimiters(token);
        SPOKEN_DIGIT_REPETITIONS
            .iter()
            .find(|(word, _)| trimmed.eq_ignore_ascii_case(word))
            .map(|(_, count)| *count)
    };
    let is_separator = |token: &str| {
        let trimmed = trim_token_delimiters(token);
        SPOKEN_RUN_SEPARATORS
            .iter()
            .any(|word| trimmed.eq_ignore_ascii_case(word))
    };

    let mut i = start;
    let mut digits = String::new();
    let mut pending_repetition = 0usize;
    let mut active = false;
    while i < tokens.len() {
        let token = tokens[i];
        if pending_repetition > 0 {
            if let Some(digit) = digit_of(token) {
                for _ in 0..pending_repetition {
                    digits.push(char::from(b'0' + digit));
                }
                pending_repetition = 0;
                i += 1;
                continue;
            }
            break;
        }
        if !active {
            if trim_token_delimiters(token).eq_ignore_ascii_case("plus") {
                active = true;
                i += 1;
                continue;
            }
            if digit_of(token).is_some() || repetition_of(token).is_some() || is_separator(token) {
                // Start the run on this token; the active branch consumes it.
                active = true;
                continue;
            }
            break;
        }
        if let Some(digit) = digit_of(token) {
            digits.push(char::from(b'0' + digit));
            i += 1;
            continue;
        }
        if let Some(repetition) = repetition_of(token) {
            pending_repetition = repetition;
            i += 1;
            continue;
        }
        if is_separator(token) {
            i += 1;
            continue;
        }
        break;
    }
    if digits.len() >= SPOKEN_DIGIT_RUN_MIN_DIGITS && i > start {
        Some((i, digits.len()))
    } else {
        None
    }
}

/// Known top-level domains a spoken address may end with. Requiring a real TLD keeps ordinary
/// sentences out: "dropped at five dot five dollars" or "meet at the office" never matches, while
/// "at tinycut dot dev" does. Mirrors the client-side detector's `EMAIL_TLD_ALTERNATIVES`.
const SPOKEN_EMAIL_TLDS: [&str; 36] = [
    "com", "net", "org", "edu", "gov", "mil", "int", "io", "dev", "app", "ai", "co", "me", "tv",
    "fm", "info", "biz", "xyz", "online", "site", "space", "tech", "store", "cloud", "vn", "uk",
    "us", "ca", "au", "nz", "de", "fr", "jp", "cn", "in", "sg",
];

/// Splits `_+(at|dot)_+` runs — the underscore-joined spoken-email shape some ASR engines emit
/// (`john_doe_at_gmail_dot_com` → `john_doe at gmail dot com`) — onto whitespace token boundaries,
/// so the spoken-email scan tokenizes them exactly like the spaces the client-side detector's
/// normalization produces.
fn normalize_spoken_email_underscores(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut out = String::with_capacity(input.len() + 8);
    let mut copied_until = 0usize;
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        if bytes[cursor] != b'_' {
            cursor += 1;
            continue;
        }
        let mut run_end = cursor;
        while run_end < bytes.len() && bytes[run_end] == b'_' {
            run_end += 1;
        }
        let rest = &lower[run_end..];
        // "dot_" is checked first so `_dot_` is never mistaken for a bare `_` run followed by "ot".
        let word = if rest.starts_with("dot_") {
            Some("dot")
        } else if rest.starts_with("at_") {
            Some("at")
        } else {
            None
        };
        if let Some(word) = word {
            let mut word_end = run_end + word.len();
            while word_end < bytes.len() && bytes[word_end] == b'_' {
                word_end += 1;
            }
            out.push_str(&input[copied_until..cursor]);
            out.push(' ');
            out.push_str(word);
            out.push(' ');
            copied_until = word_end;
            cursor = word_end;
        } else {
            cursor = run_end;
        }
    }
    out.push_str(&input[copied_until..]);
    out
}

/// `true` when `token` is a piece of a spoken email's local part — letters, digits, and the
/// `. _ % + -` connectors ASR keeps when it spells a name out ("john dot doe", "john_doe").
fn is_spoken_email_local_part(token: &str) -> bool {
    let trimmed = trim_token_delimiters(token);
    !trimmed.is_empty()
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-'))
}

/// `true` when `token` is a spoken domain label: it starts and ends with an alphanumeric and may
/// contain hyphens in between ("tinycut", "my-site").
fn is_spoken_email_domain_label(token: &str) -> bool {
    let chars: Vec<char> = trim_token_delimiters(token).chars().collect();
    !chars.is_empty()
        && chars.first().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.last().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.iter().all(|c| c.is_ascii_alphanumeric() || *c == '-')
}

/// `true` when `token` is a domain already written in dotted form ("gmail.com", "tinycut.co.uk").
/// This is the written equivalent of the spoken `label dot tld` shape: ASR engines routinely
/// transcribe a read-aloud domain with a literal dot ("john dot doe at gmail.com"), and that form
/// must be redacted exactly like the fully spoken one or the address leaks into telemetry.
/// Every segment before the last must be a valid domain label and the final segment must be a
/// known TLD, so versions ("1.2"), decimals ("3.14") and bare words never qualify.
fn is_dotted_email_domain(token: &str) -> bool {
    let segments: Vec<&str> = trim_token_delimiters(token).split('.').collect();
    // The dotted form needs at least one dot: label(.label)* . TLD
    if segments.len() < 2 {
        return false;
    }
    for seg in &segments[..segments.len() - 1] {
        if !is_spoken_email_domain_label(seg) {
            return false;
        }
    }
    is_spoken_email_tld(segments[segments.len() - 1])
}

fn is_spoken_keyword(token: &str, word: &str) -> bool {
    trim_token_delimiters(token).eq_ignore_ascii_case(word)
}
fn is_spoken_email_tld(token: &str) -> bool {
    let trimmed = trim_token_delimiters(token);
    SPOKEN_EMAIL_TLDS
        .iter()
        .any(|tld| tld.eq_ignore_ascii_case(trimmed))
}

/// Scans a spoken-email run starting at `tokens[start]` — `<local part> (dot <part>)* at <domain>
/// (dot <known TLD>)+`, e.g. "john dot doe at gmail dot com" — and returns the index just past
/// the run. The domain may also arrive already written with dots ("john dot doe at gmail.com"),
/// in which case the known TLD is its final segment. The trailing TLD group is mandatory and must
/// be a known one, so ordinary sentences ("meet at the office", "dropped at five dot five dollars",
/// "version 1.2") never match.
/// Tokens are matched delimiter-trimmed and case-insensitively.
///
/// A read past the last token is a non-match, never an abort: a dictation that ends on its own
/// TLD ("reach me john dot doe at gmail dot com" — the most natural way to say an address)
/// consumes every token and then loops one step past the end, so the scan must recognize the
/// completed run instead of bailing out with `?` and letting the address ride through as prose.
/// Mirrors the client-side mirror's `tokens[i] ?? ""` reads.
fn scan_spoken_email_run(tokens: &[&str], start: usize) -> Option<usize> {
    // Out-of-range reads behave like the empty token every predicate rejects.
    let at = |i: usize| tokens.get(i).copied().unwrap_or("");
    let mut i = start;
    if !is_spoken_email_local_part(at(i)) {
        return None;
    }
    i += 1;
    while is_spoken_keyword(at(i), "dot") {
        if is_spoken_email_local_part(at(i + 1)) {
            i += 2;
        } else {
            break;
        }
    }
    if !is_spoken_keyword(at(i), "at") {
        return None;
    }
    i += 1;
    let mut tld_groups = 0usize;
    if is_dotted_email_domain(at(i)) {
        // Written dotted form ("gmail.com", "tinycut.co.uk"): the known TLD is the final
        // segment, so the single token is the whole domain and satisfies the mandatory TLD
        // group in one step. The spoken `dot <TLD>` loop below does not apply to it.
        i += 1;
        tld_groups = 1;
    } else {
        if !is_spoken_email_domain_label(at(i)) {
            return None;
        }
        i += 1;
        while is_spoken_keyword(at(i), "dot") {
            if is_spoken_email_tld(at(i + 1)) {
                i += 2;
                tld_groups += 1;
            } else {
                break;
            }
        }
    }
    if tld_groups == 0 { None } else { Some(i) }
}

fn is_numeric_sequence_token(token: &str) -> bool {
    let trimmed = trim_token_delimiters(token);
    let mut digits = 0usize;
    for ch in trimmed.chars() {
        if ch.is_ascii_digit() {
            digits += 1;
        } else if !matches!(ch, '-' | '.' | '+' | '(' | ')') {
            return false;
        }
    }
    digits > 0
}

/// True when `val` carries a well-known provider secret prefix. The shape set is mirrored by
/// the on-screen classifier (`tinycut-vision-shield::image_ops::has_secret_token`) and the
/// TypeScript scrubber/detector in `apps/ui-web`, so a secret is scrubbed, flagged, or left
/// alone identically in every path.
fn is_secret_value(val: &str) -> bool {
    let trimmed = trim_token_delimiters(val);
    let lower = trimmed.to_ascii_lowercase();
    (lower.starts_with("sk-") && trimmed.len() >= 12)
        || lower.starts_with("sk_live_")
        || lower.starts_with("rk_live_")
        || lower.starts_with("pk_live_")
        || lower.starts_with("ghp_")
        || lower.starts_with("gho_")
        || lower.starts_with("ghu_")
        || lower.starts_with("ghs_")
        || lower.starts_with("ghr_")
        || lower.starts_with("github_pat_")
        // `aiza`/`akia` collide with ordinary words (the surname "Aizawa", the brand
        // "Akia"), and the on-screen classifier (`has_secret_token`) only counts them
        // as keys at 16+ characters — a real AWS access key id is 20 characters and a
        // Google API key is 39. Without this floor the scrubber would destroy such a
        // word in the preview and telemetry while the classifier leaves it alone.
        || (lower.starts_with("aiza") && trimmed.len() >= 16)
        || (lower.starts_with("akia") && trimmed.len() >= 16)
        || lower.starts_with("xoxb-")
        || lower.starts_with("xoxp-")
        || lower.starts_with("xoxa-")
        || lower.starts_with("xoxr-")
        || lower.starts_with("xoxs-")
        || lower.starts_with("xapp-")
        // `hf_` is short enough to appear in ordinary identifiers (`hf_model_path`), so only a
        // real Hugging Face token's length (34+ characters past the prefix) counts.
        || (lower.starts_with("hf_") && trimmed.len() >= 20)
}

/// Armor markers of a PEM-style block: `-----BEGIN … -----` and `-----END … -----`. Matched
/// case-insensitively by searching them (lowercased) inside the lowercased haystack.
const ARMOR_BEGIN: &str = "-----begin";
const ARMOR_END: &str = "-----end";
const ARMOR_MARK: &str = "-----";

/// Assignment keys whose plaintext values count as secret leaks. Mirrors
/// `tinycut_vision_shield::image_ops::CREDENTIAL_KEYS` so both scrubbers agree.
const CREDENTIAL_KEYS: [&str; 14] = [
    "password",
    "passwd",
    "passphrase",
    "pwd",
    "secret",
    "secret_key",
    "client_secret",
    "api_key",
    "apikey",
    "access_key",
    "access_token",
    "auth_token",
    "refresh_token",
    "private_key",
];

/// Collapses every PEM **private-key** block into one `[REDACTED_KEY]` marker, including blocks
/// whose `END` marker was clipped off. Certificates and public keys are left intact so an
/// innocuous paste is not destroyed. A `BEGIN` marker with no key body under it (prose that merely
/// mentions the marker) is replaced by the marker alone rather than swallowing the rest of the text.
fn redact_armored_private_keys(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;

    while let Some(rel) = lower[cursor..].find(ARMOR_BEGIN) {
        let begin_at = cursor + rel;
        let label_at = begin_at + ARMOR_BEGIN.len();
        let Some(close_rel) = lower[label_at..].find(ARMOR_MARK) else {
            // A clipped `-----BEGIN` marker: drop the tail rather than risk leaking key material.
            out.push_str(&input[cursor..begin_at]);
            return out;
        };
        let label_end = label_at + close_rel;
        let marker_end = label_end + ARMOR_MARK.len();

        if !lower[label_at..label_end].contains("private") {
            out.push_str(&input[cursor..marker_end]);
            cursor = marker_end;
            continue;
        }

        let block_end = match lower[label_end..].find(ARMOR_END) {
            Some(end_rel) => {
                let keyword_end = label_end + end_rel + ARMOR_END.len();
                match lower[keyword_end..].find(ARMOR_MARK) {
                    Some(mark_rel) => keyword_end + mark_rel + ARMOR_MARK.len(),
                    None => input.len(),
                }
            }
            None if has_wrapped_base64_body(&input[marker_end..]) => input.len(),
            None => marker_end,
        };

        out.push_str(&input[cursor..begin_at]);
        out.push_str("[REDACTED_KEY]");
        cursor = block_end;
    }

    out.push_str(&input[cursor..]);
    out
}

/// `true` when `rest` holds a line of base64 key material (≥ 24 base64 chars), the signature of a
/// real private-key body rather than ordinary text that happens to mention `BEGIN`.
fn has_wrapped_base64_body(rest: &str) -> bool {
    rest.lines().any(|line| {
        let trimmed = line.trim();
        trimmed.len() >= 24
            && trimmed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
    })
}

/// Returns the canonical key when `token` is a `password`-style label that introduces a value —
/// `password:` / `password=` / `password = hunter2`. A bare mention in prose is not a label.
fn credential_label_token(token: &str, next: Option<&str>) -> Option<&'static str> {
    let bare = trim_token_delimiters(token).to_ascii_lowercase();
    let key = CREDENTIAL_KEYS
        .iter()
        .copied()
        .find(|candidate| *candidate == bare)?;
    let carries_separator = token
        .trim_end()
        .chars()
        .last()
        .is_some_and(|c| c == ':' || c == '=');
    if carries_separator || next == Some("=") {
        Some(key)
    } else {
        None
    }
}

/// `true` when a credential token holds a real (non-masked) secret value of at least 4 chars.
fn is_plaintext_credential_value(token: &str) -> bool {
    let trimmed = trim_token_delimiters(token);
    !trimmed.is_empty()
        && !trimmed.starts_with("[REDACTED")
        && trimmed.chars().count() >= 4
        && !is_masked_placeholder(trimmed)
}

/// `true` when a credential value is only mask characters (an already-redacted field).
fn is_masked_placeholder(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| matches!(c, '*' | '\u{2022}' | 'x' | 'X' | '.' | '-' | '_'))
}

/// Detects compact JWTs (`eyJ….eyJ….signature`), mirroring the screen-recording classifier: three
/// base64url segments whose first is the base64 encoding of `{"`.
fn is_jwt_token(trimmed: &str) -> bool {
    let mut parts = trimmed.split('.');
    let head = parts.next().unwrap_or("");
    if !head.starts_with("eyJ") {
        return false;
    }
    let second = parts.next().unwrap_or("");
    let third = parts.next().unwrap_or("");
    parts.next().is_none()
        && [head, second, third].iter().all(|part| {
            part.len() >= 4
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
}

/// `true` when a `scheme://…` URL carries `user:password@` userinfo, e.g.
/// `postgres://admin:s3cret@db.internal:5432/analytics`. Userinfo without a password
/// (`https://user@site.com`) never matches.
fn has_url_userinfo_password(lower: &str) -> bool {
    let mut search_from = 0usize;
    while let Some(rel) = lower[search_from..].find("://") {
        let rest = &lower[search_from + rel + 3..];
        let authority = rest
            .split(|c: char| c == '/' || c == '?' || c == '#' || c.is_whitespace())
            .next()
            .unwrap_or("");
        if let Some(at) = authority.find('@')
            && authority[..at].contains(':')
        {
            return true;
        }
        search_from += rel + 3;
    }
    false
}

/// True for a PEM armor body line: long enough to be wrapped base64, drawn only from the base64
/// alphabet (`A-Za-z0-9+/=`), and carrying at least one letter. Pure-digit runs (phone numbers,
/// card numbers, IDs) carry no letters and short tokens fall below the length floor, so the
/// bare-number scrubber still catches them; only letter-bearing base64 — a certificate's or a
/// public key's body — is exempt. The 24-character floor matches `has_wrapped_base64_body`.
fn is_base64_armor_body(token: &str) -> bool {
    token.len() >= 24
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
        && token.chars().any(|c| c.is_ascii_alphabetic())
}

fn scrub_value_kind(trimmed: &str) -> Option<&'static str> {
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("://") && has_url_userinfo_password(&lower) {
        return Some("[REDACTED_URL]");
    }
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.contains("](http://")
        || lower.contains("](https://")
    {
        return Some("[REDACTED_URL]");
    }
    if is_jwt_token(trimmed) {
        return Some("[REDACTED_TOKEN]");
    }
    if trimmed.contains('@') && trimmed.contains('.') {
        return Some("[REDACTED_EMAIL]");
    }
    if is_secret_value(trimmed) {
        return Some("[REDACTED_KEY]");
    }
    let digit_count = trimmed.chars().filter(|c| c.is_ascii_digit()).count();
    // A PEM armor body (a certificate's or public key's base64) is digit-dense — 10 of the 64
    // base64 characters are digits — so a wrapped line routinely carries 9+ digits.
    // `redact_armored_private_keys` deliberately preserves certificates and public keys so an
    // innocuous paste is not destroyed, so the bare-number rule must not re-destroy that body.
    // Pure-digit runs (phone, card, CCCD) carry no letters and are still scrubbed here.
    if digit_count >= 9 && !is_base64_armor_body(trimmed) {
        return Some("[REDACTED_NUMBER]");
    }
    None
}

fn scrub_token(token: &str) -> String {
    let trimmed = trim_token_delimiters(token);
    // Check `key=value` assignments first (e.g., `token=sk-1234567890abcdef`, `url=https://...`)
    // unless the whole token is already a URL (which can contain query `=` parameters).
    let lower = trimmed.to_ascii_lowercase();
    let is_url = lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.contains("](http://")
        || lower.contains("](https://");
    if !is_url && let Some((lhs, rhs)) = trimmed.split_once('=') {
        let rhs_trimmed = trim_token_delimiters(rhs);
        let lhs_key = trim_token_delimiters(lhs).to_ascii_lowercase();
        if CREDENTIAL_KEYS.contains(&lhs_key.as_str()) && is_plaintext_credential_value(rhs) {
            return format!("{lhs}=[REDACTED_KEY]");
        }
        if let Some(redacted) = scrub_value_kind(rhs_trimmed) {
            return format!("{lhs}={redacted}");
        }
    }
    // Single-token `password:hunter2` / `api_key:sk-...` pairs (a colon with no space) are the
    // shape a config paste or log line actually carries, and the on-screen classifier flags
    // them too — so the scrubber must redact them as well, or the very secret the classifier
    // would beep rides through opt-in telemetry as ordinary prose. The marker normalizes to
    // `key=[REDACTED_KEY]`, the same shape the multi-token `api_key: abc123` path emits.
    if !is_url
        && !trimmed.contains("://")
        && let Some((lhs, rhs)) = trimmed.split_once(':')
    {
        let lhs_key = trim_token_delimiters(lhs).to_ascii_lowercase();
        if CREDENTIAL_KEYS.contains(&lhs_key.as_str()) && is_plaintext_credential_value(rhs) {
            return format!("{lhs_key}=[REDACTED_KEY]");
        }
        // Mirror the `=` path for every other key: a glued value that is itself a
        // recognizable secret shape (JWT, email, provider token, 9+-digit identifier)
        // is scrubbed under *any* label. The on-screen classifier splits OCR text on
        // `=`/`:` and flags those shapes regardless of the key, so `session: eyJ…`
        // (spaced) and `session:eyJ…` (glued — the shape a log line or config paste
        // carries) must never disagree, or a secret the classifier beeps rides
        // through opt-in telemetry as ordinary prose.
        if let Some(redacted) = scrub_value_kind(trim_token_delimiters(rhs)) {
            return format!("{lhs}={redacted}");
        }
    }
    if let Some(redacted) = scrub_value_kind(trimmed) {
        return redacted.into();
    }
    token.to_string()
}

/// Checks both user opt-in consent and the project's NDA/Private lock.
/// Always compiled in so NDA enforcement is auditable across all builds.
pub fn can_send_telemetry(user_opted_in: bool, project: &Project) -> bool {
    user_opted_in && project.allow_cloud_or_telemetry().is_ok()
}

/// On-device PII scrubber for manual label corrections across all features.
/// Always compiled in so every build enforces PII redaction before storage or upload.
pub fn scrub_label_correction(feedback: &LabelCorrectionFeedback) -> LabelCorrectionFeedback {
    LabelCorrectionFeedback {
        id: feedback.id,
        feature: feedback.feature,
        correction: feedback.correction,
        machine_label: feedback.machine_label.as_deref().map(scrub_pii),
        user_label: feedback.user_label.as_deref().map(scrub_pii),
        machine_text: feedback.machine_text.as_deref().map(scrub_pii),
        user_text: feedback.user_text.as_deref().map(scrub_pii),
        machine_bbox: feedback.machine_bbox,
        user_bbox: feedback.user_bbox,
        machine_start_ms: feedback.machine_start_ms,
        machine_end_ms: feedback.machine_end_ms,
        user_start_ms: feedback.user_start_ms,
        user_end_ms: feedback.user_end_ms,
        model_version: feedback.model_version.clone(),
        machine_confidence: feedback.machine_confidence,
        locale: feedback.locale.clone(),
        content_domain: feedback.content_domain.clone(),
        created_at_unix: feedback.created_at_unix,
    }
}

/// Endpoint configuration for connecting the open-source client to a compatible
/// `/v1/*` TinyCut API server (hosted or self-hosted).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiEndpointConfig {
    pub base_url: String,
    pub auth_token: Option<String>,
}

impl ApiEndpointConfig {
    pub fn new(base_url: impl Into<String>, auth_token: Option<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            auth_token,
        }
    }

    /// Reads `TINYCUT_API_BASE_URL` from the environment if set and non-empty.
    pub fn from_env(auth_token: Option<String>) -> Option<Self> {
        let raw = std::env::var(API_BASE_URL_ENV).ok()?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(Self::new(trimmed, auth_token))
    }

    pub fn endpoint(&self, path: &str) -> String {
        let suffix = path.trim_start_matches('/');
        format!("{}/{}", self.base_url, suffix)
    }

    /// Resolves either an absolute `http(s)://` URL or a server-relative path against `base_url`.
    pub fn resolve_url(&self, path_or_url: &str) -> String {
        let trimmed = path_or_url.trim();
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            trimmed.to_string()
        } else {
            self.endpoint(trimmed)
        }
    }
}

#[cfg(any(feature = "cloud-boost", feature = "telemetry"))]
fn is_safe_transport_url(raw: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw.trim()) else {
        return false;
    };
    match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" => {
            url.username().is_empty()
                && url.password().is_none()
                && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
        }
        _ => false,
    }
}

#[cfg(feature = "cloud-boost")]
fn is_same_origin(base_url: &str, target_url: &str) -> bool {
    let (Ok(base), Ok(target)) = (
        reqwest::Url::parse(base_url.trim()),
        reqwest::Url::parse(target_url.trim()),
    ) else {
        return false;
    };
    base.scheme() == target.scheme()
        && base.host_str() == target.host_str()
        && base.port_or_known_default() == target.port_or_known_default()
}

#[cfg(any(feature = "cloud-boost", feature = "telemetry"))]
fn build_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent("tinycut/0.1")
        .connect_timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

#[cfg(any(feature = "cloud-boost", feature = "telemetry"))]
fn with_optional_auth(
    req: reqwest::RequestBuilder,
    auth_token: Option<&str>,
) -> reqwest::RequestBuilder {
    match auth_token {
        Some(tok) if !tok.trim().is_empty() => req.bearer_auth(tok.trim()),
        _ => req,
    }
}

/// Largest slice of a failed response body read in order to decode the `/v1` error envelope.
///
/// The envelope is a few hundred bytes, so anything larger is a proxy error page or a hostile
/// peer; reading past this bound would let a remote server grow the client's heap without limit.
#[cfg(any(feature = "cloud-boost", feature = "telemetry"))]
pub const MAX_ERROR_BODY_BYTES: usize = 16 * 1024;

/// A non-success response from a `/v1` endpoint, decoded.
///
/// The control plane answers every rejection with the structured `ApiErrorEnvelope` from
/// `tinycut-core-domain`, and every call in this crate reports that envelope instead of a bare
/// `returned HTTP 503`. That is the difference between a Studio that can say *"cloud boost is at
/// capacity; try again shortly"* and one that can only say *something went wrong*, and between a
/// retry the server invited and a malformed request the user must fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerRejection {
    /// HTTP status the server answered with.
    pub status: u16,
    /// Stable `error.code`, or `http_<status>` when the body was not a `/v1` envelope.
    pub code: String,
    /// Human-readable, PII-free explanation: the server's own message when it supplied one.
    pub message: String,
    /// Whether the server says the work can be repeated safely (`service_unavailable`, or a
    /// 5xx from something in front of it that never spoke `/v1`).
    pub retryable: bool,
}

impl ServerRejection {
    /// Builds a rejection for a body that was not a `/v1` error envelope: a load balancer's
    /// empty `502`, an HTML error page, or an object store's XML `AccessDenied` on a presigned
    /// `PUT`. A 5xx is the peer's fault and is worth one retry; a 4xx is this request's fault and
    /// repeating it cannot help.
    fn without_envelope(status: u16) -> Self {
        Self {
            status,
            code: format!("http_{status}"),
            message: format!(
                "the server returned HTTP {status} without a TinyCut /v1 error envelope"
            ),
            retryable: (500..600).contains(&status),
        }
    }
}

impl std::fmt::Display for ServerRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} [{}, HTTP {}]", self.message, self.code, self.status)
    }
}

/// Decodes the structured `/v1` error envelope out of a failed response body.
///
/// Falls back to a synthesized [`ServerRejection`] carrying `http_<status>` when the body is
/// absent, oversized, not JSON, or not the envelope — so a failure is never *less* informative
/// than the bare status used to be. Deliberately free of any feature gate: an air-gapped build
/// can still decode a captured envelope, and the rule stays testable without a network stack.
pub fn decode_server_error(status: u16, body: &[u8]) -> ServerRejection {
    let Some(envelope) = ApiErrorEnvelope::parse(body) else {
        return ServerRejection::without_envelope(status);
    };
    let ApiErrorEnvelope { error } = envelope;
    let message = error.message.trim().to_string();
    ServerRejection {
        status,
        retryable: error.is_retryable(),
        code: error.code,
        message: if message.is_empty() {
            format!("the server returned HTTP {status}")
        } else {
            message
        },
    }
}

/// Largest response body this client will buffer for the OTA model manifest
/// (`GET /v1/models/manifest`). A catalog of model artifacts is a few kilobytes of JSON;
/// anything near a megabyte is a misrouted or hostile peer, not a manifest.
pub const MAX_MANIFEST_BYTES: usize = 1024 * 1024;

/// Largest response body this client will buffer for a job status snapshot
/// (`GET /v1/jobs/{id}`). The snapshot is a handful of scalar fields and one short message;
/// 256 KiB is already orders of magnitude more than any real backend writes.
pub const MAX_JOB_STATUS_BYTES: usize = 256 * 1024;

/// Largest response body this client will buffer for a cancellation receipt
/// (`DELETE /v1/jobs/{id}`). Three scalars; the bound exists so the read path is capped like
/// every other one, not because a real backend writes anywhere near it.
pub const MAX_JOB_CANCELLATION_BYTES: usize = 16 * 1024;

/// Reads a **success** JSON response body, capped so a runaway or hostile backend can never
/// spend the client's memory: `resp.bytes()` buffers whatever the peer keeps streaming, which
/// is exactly the failure mode [`SseStreamLimits`] exists to prevent on the streaming path.
///
/// The cap is enforced twice: a `Content-Length` over the bound is refused before a single
/// body byte is read, and a body that grows past the cap mid-stream aborts the read with an
/// actionable error instead of being buffered. `fetch_job_result` passes the SSE path's own
/// [`SseStreamLimits::max_frame_bytes`] so a stored payload too large to have arrived as an
/// SSE frame is refused here identically, on the recovery path too.
#[cfg(feature = "cloud-boost")]
async fn read_json_body_capped(
    resp: reqwest::Response,
    max_bytes: usize,
    what: &str,
) -> DomainResult<Vec<u8>> {
    if let Some(len) = resp.content_length()
        && len > max_bytes as u64
    {
        return Err(DomainError::Inference(format!(
            "{what} body announces {len} bytes, over this client's {max_bytes} byte cap for a {what} response; refusing to buffer a runaway response"
        )));
    }
    let mut stream = std::pin::pin!(resp.bytes_stream());
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(|e| DomainError::Inference(format!("failed reading {what} body: {e}")))?;
        body.extend_from_slice(&chunk);
        if body.len() > max_bytes {
            return Err(DomainError::Inference(format!(
                "{what} body grew past this client's {max_bytes} byte cap; refusing to buffer a runaway response"
            )));
        }
    }
    Ok(body)
}

/// Reads at most [`MAX_ERROR_BODY_BYTES`] of a failed response body.
#[cfg(any(feature = "cloud-boost", feature = "telemetry"))]
async fn read_error_body(resp: reqwest::Response) -> Vec<u8> {
    use futures_util::StreamExt;

    // `resp.bytes()` would buffer whatever the peer sends; a rejected request must never be able
    // to spend the client's memory, so the body is capped before it is decoded.
    let mut stream = std::pin::pin!(resp.bytes_stream());
    let mut body = Vec::new();
    while body.len() < MAX_ERROR_BODY_BYTES {
        match stream.next().await {
            Some(Ok(chunk)) => body.extend_from_slice(&chunk),
            Some(Err(_)) | None => break,
        }
    }
    body.truncate(MAX_ERROR_BODY_BYTES);
    body
}

/// Reads the `/v1` protocol version a peer announced in its [`PROTOCOL_VERSION_HEADER`] response
/// header, returning `Some(version)` when it is a version this client does **not** implement
/// (everything except an exact [`PROTOCOL_VERSION`] match).
///
/// A compatible backend stamps the version it speaks on ordinary responses — the same value
/// `GET /v1/version` returns in its body — so a client that never ran the startup probe still
/// gets one clear "backend speaks v2" refusal instead of a confusing DTO decode failure against
/// a contract it was never written for. An absent, empty, or non-UTF-8 header stays compatible:
/// a stripping proxy or a peer older than the convention must not wedge jobs over an *unknown*
/// version, only an *explicitly different* one refuses the backend.
#[cfg(any(feature = "cloud-boost", feature = "telemetry"))]
pub fn protocol_version_mismatch(headers: &reqwest::header::HeaderMap) -> Option<String> {
    let raw = headers.get(PROTOCOL_VERSION_HEADER)?.to_str().ok()?;
    let version = raw.trim();
    if version.is_empty() {
        return None;
    }
    if ServerVersionInfo::new(version).supports(PROTOCOL_VERSION) {
        None
    } else {
        Some(version.to_string())
    }
}

/// Turns a failed `/v1` response into the `DomainError` every client call already returns, with
/// the server's own code and message quoted in it.
#[cfg(any(feature = "cloud-boost", feature = "telemetry"))]
async fn rejection_error(what: &str, url: &str, resp: reqwest::Response) -> DomainError {
    let status = resp.status().as_u16();
    let body = read_error_body(resp).await;
    rejection_domain_error(what, url, decode_server_error(status, &body))
}

/// Formats an already-decoded [`ServerRejection`] the same way [`rejection_error`] formats a
/// failed response, so a caller that decoded the envelope itself (to decide whether to retry)
/// still reports the identical `"… [code, HTTP status]"` text.
#[cfg(any(feature = "cloud-boost", feature = "telemetry"))]
fn rejection_domain_error(what: &str, url: &str, rejection: ServerRejection) -> DomainError {
    DomainError::Inference(format!("{what} {url} rejected: {rejection}"))
}

/// Scrubs and packages opt-in subtitle corrections into a wire-ready `TextDiffTelemetryBatch`.
/// Returns `None` if the user has not opted in, the project is NDA-locked, or `diffs` is empty.
#[cfg(feature = "telemetry")]
pub fn build_scrubbed_text_diff_batch(
    user_opted_in: bool,
    project: &Project,
    anonymous_client_id: impl Into<String>,
    app_version: impl Into<String>,
    asr_model_version: impl Into<String>,
    llm_model_version: Option<String>,
    diffs: &[EditDiff],
) -> Option<TextDiffTelemetryBatch> {
    if !can_send_telemetry(user_opted_in, project) || diffs.is_empty() {
        return None;
    }

    let corrections = diffs
        .iter()
        .map(|d| EditDiff {
            raw_asr: scrub_pii(&d.raw_asr),
            llm_draft: d.llm_draft.as_deref().map(scrub_pii),
            user_final: scrub_pii(&d.user_final),
            edit_type: d.edit_type,
            audio_clip_ref: None,
            // The scrub rewrites text, never time: the caller's stamp is the stamp the correction
            // was made at, and a rebuild that re-dated rows would misreport every queued one.
            created_at_unix: d.created_at_unix,
        })
        .collect();

    Some(TextDiffTelemetryBatch {
        anonymous_client_id: anonymous_client_id.into(),
        app_version: app_version.into(),
        asr_model_version: asr_model_version.into(),
        llm_model_version,
        locale: project.locale.clone(),
        content_domain: project.content_domain.clone(),
        corrections,
    })
}

/// Scrubs and packages opt-in manual label corrections into a wire-ready
/// `LabelCorrectionTelemetryBatch`.
/// Returns `None` if the user has opted out, the project is NDA-locked, or `corrections` is empty.
#[cfg(feature = "telemetry")]
pub fn build_scrubbed_label_correction_batch(
    user_opted_in: bool,
    project: &Project,
    anonymous_client_id: impl Into<String>,
    app_version: impl Into<String>,
    corrections: &[LabelCorrectionFeedback],
) -> Option<LabelCorrectionTelemetryBatch> {
    if !can_send_telemetry(user_opted_in, project) || corrections.is_empty() {
        return None;
    }

    let scrubbed = corrections.iter().map(scrub_label_correction).collect();
    Some(LabelCorrectionTelemetryBatch {
        anonymous_client_id: anonymous_client_id.into(),
        app_version: app_version.into(),
        locale: project.locale.clone(),
        content_domain: project.content_domain.clone(),
        corrections: scrubbed,
    })
}

/// Serialized byte cost of one correction, not counting its separator.
///
/// `u64::MAX` for a correction that will not serialize, which parks it in a window of its own
/// rather than letting an unmeasurable cost make every later window look free.
#[cfg(feature = "telemetry")]
fn correction_wire_costs<T: Serialize>(corrections: &[T]) -> Vec<u64> {
    corrections
        .iter()
        .map(|correction| {
            serde_json::to_vec(correction)
                .map(|bytes| bytes.len() as u64)
                .unwrap_or(u64::MAX)
        })
        .collect()
}

/// Cuts `total` corrections into windows that satisfy **both** published `/v1` request bounds:
/// at most [`MAX_CORRECTIONS_PER_BATCH`] rows and at most [`MAX_REQUEST_BODY_BYTES`] serialized
/// bytes, calling `build(offset, len)` per window.
///
/// Returns nothing for an empty input, so a caller never emits a batch the endpoint would reject
/// for holding no corrections.
///
/// The two bounds are independent, and honoring only the row bound is not enough: a correction's
/// *width* is not bounded by the row count, so `MAX_CORRECTIONS_PER_BATCH` rows of long text or
/// long opaque handles can still clear the byte ceiling — and a body over it is refused **whole**
/// with a non-retryable `payload_too_large`, the same permanent wedge the row split exists to
/// prevent, reached by a different door. `envelope_bytes` is the serialized size of the batch
/// `build(0, 0)` produces, i.e. the fixed envelope with an empty `corrections` array; a window of
/// `n` corrections therefore costs `envelope - 2 + sum(costs)`, exact rather than estimated,
/// because serde's JSON output does not depend on surrounding context.
///
/// A single correction wider than the ceiling still gets a window of its own: dropping the row
/// would silently lose telemetry the user asked to send, so the request goes out and the server's
/// own `413` — which names the bound — is the honest answer.
///
/// `ceiling` is a parameter rather than a direct read of [`MAX_REQUEST_BODY_BYTES`] only so a test
/// can drive the packing against a small, exact budget; both callers pass the published constant.
#[cfg(feature = "telemetry")]
fn chunk_corrections<T>(
    total: usize,
    costs: &[u64],
    envelope_bytes: u64,
    ceiling: u64,
    build: impl Fn(usize, usize) -> T,
) -> Vec<T> {
    if total == 0 || costs.len() != total {
        return Vec::new();
    }
    // The empty `corrections` array's two brackets are replaced by the elements themselves.
    let envelope = envelope_bytes.saturating_sub(2);
    let row_limit = MAX_CORRECTIONS_PER_BATCH.min(total).max(1);

    let mut out = Vec::new();
    let mut start = 0usize;
    // Sum of the corrections' own bytes only — the envelope and the separators are added when a
    // window's total is costed, never carried in here.
    let mut sum = 0u64;
    let mut count = 0usize;
    for (index, &cost) in costs.iter().take(total).enumerate() {
        let next_sum = sum.saturating_add(cost);
        let next_count = count + 1;
        // The window this correction would join: the envelope with its empty `[]` removed, the
        // corrections themselves, and the `count - 1` commas that separate them.
        let bytes = envelope
            .saturating_add(next_sum)
            .saturating_add(next_count.saturating_sub(1) as u64);
        let over_rows = count >= row_limit;
        // `count > 0` keeps a lone oversized correction schedulable instead of looping forever.
        let over_bytes = count > 0 && bytes > ceiling;
        if over_rows || over_bytes {
            out.push(build(start, count));
            start = index;
            sum = cost;
            count = 1;
        } else {
            sum = next_sum;
            count = next_count;
        }
    }
    out.push(build(start, count));
    out
}

/// Splits one text-diff batch into batches `POST /v1/telemetry/text-diffs` will accept, in order.
///
/// The `/v1` contract bounds this request twice — [`MAX_CORRECTIONS_PER_BATCH`] rows **and**
/// [`MAX_REQUEST_BODY_BYTES`] serialized bytes — and an over-limit batch is refused **whole** with
/// a non-retryable code, never trimmed and accepted. An offline queue that grew past either bound
/// therefore has to be drained in wire-sized steps: sending it as one request fails every sync
/// cycle, forever, on a payload the caller believes is legal. See [`chunk_corrections`].
///
/// Each returned batch repeats the caller's anonymous id, app/ASR/LLM versions, locale and content
/// domain, and keeps correction order, so a server may store the pieces back-to-back without
/// reordering or re-attributing anything. An empty batch splits into no batches at all.
#[cfg(feature = "telemetry")]
pub fn split_text_diff_batch(batch: &TextDiffTelemetryBatch) -> Vec<TextDiffTelemetryBatch> {
    chunk_corrections(
        batch.corrections.len(),
        &correction_wire_costs(&batch.corrections),
        serde_json::to_vec(&TextDiffTelemetryBatch {
            anonymous_client_id: batch.anonymous_client_id.clone(),
            app_version: batch.app_version.clone(),
            asr_model_version: batch.asr_model_version.clone(),
            llm_model_version: batch.llm_model_version.clone(),
            locale: batch.locale.clone(),
            content_domain: batch.content_domain.clone(),
            corrections: Vec::new(),
        })
        .map(|bytes| bytes.len() as u64)
        .unwrap_or(u64::MAX),
        MAX_REQUEST_BODY_BYTES,
        |offset, len| TextDiffTelemetryBatch {
            anonymous_client_id: batch.anonymous_client_id.clone(),
            app_version: batch.app_version.clone(),
            asr_model_version: batch.asr_model_version.clone(),
            llm_model_version: batch.llm_model_version.clone(),
            locale: batch.locale.clone(),
            content_domain: batch.content_domain.clone(),
            corrections: batch.corrections[offset..offset + len].to_vec(),
        },
    )
}

/// [`split_text_diff_batch`] for `POST /v1/telemetry/label-corrections`.
#[cfg(feature = "telemetry")]
pub fn split_label_correction_batch(
    batch: &LabelCorrectionTelemetryBatch,
) -> Vec<LabelCorrectionTelemetryBatch> {
    chunk_corrections(
        batch.corrections.len(),
        &correction_wire_costs(&batch.corrections),
        serde_json::to_vec(&LabelCorrectionTelemetryBatch {
            anonymous_client_id: batch.anonymous_client_id.clone(),
            app_version: batch.app_version.clone(),
            locale: batch.locale.clone(),
            content_domain: batch.content_domain.clone(),
            corrections: Vec::new(),
        })
        .map(|bytes| bytes.len() as u64)
        .unwrap_or(u64::MAX),
        MAX_REQUEST_BODY_BYTES,
        |offset, len| LabelCorrectionTelemetryBatch {
            anonymous_client_id: batch.anonymous_client_id.clone(),
            app_version: batch.app_version.clone(),
            locale: batch.locale.clone(),
            content_domain: batch.content_domain.clone(),
            corrections: batch.corrections[offset..offset + len].to_vec(),
        },
    )
}

/// A telemetry batch cut down to the rows a compatible backend will accept, plus the rows it held
/// back and why.
///
/// [`split_text_diff_batch`] and [`split_label_correction_batch`] size a batch against the two
/// *batch-level* bounds. These two bounds say nothing about how wide a single row may be, and a
/// row that is too wide is refused **whole**: one over-long transcript line therefore costs the
/// entire batch, and a queue drain that resubmits it loses the same batch on every sync cycle for
/// the life of the install. [`QuarantinedBatch`] is the cut that fixes that — the healthy rows go,
/// the unsendable ones stay put and are named.
///
/// Held-back rows are **not** deleted: they are quarantined, not discarded. A caller draining an
/// offline queue keeps them queued (they may become sendable — a corrected clock, a shorter
/// re-export) and reports them rather than dropping user telemetry silently.
#[cfg(feature = "telemetry")]
#[derive(Debug, Clone, PartialEq)]
pub struct QuarantinedBatch<T> {
    /// The batch with every unsendable row removed. Its `corrections` may be **empty**, which the
    /// submit methods treat as "nothing to send" rather than as a request to make.
    pub sendable: T,
    /// Offsets into the *original* batch's `corrections` that were held back, in order.
    ///
    /// Empty means the whole batch is sendable and the caller can skip the cut entirely.
    pub held_back: Vec<usize>,
    /// What held the rows back, for a caller that has to tell the user.
    ///
    /// Distinguishes the published per-row rules so the report can say "your clock is wrong" or
    /// "a queued row has no final text" instead of "a field is too long" when the rows failed for
    /// a different reason than the length bound.
    pub reasons: Vec<QuarantineReason>,
}

/// Why a telemetry row was held back by [`quarantine_text_diff_batch`] or
/// [`quarantine_label_correction_batch`].
#[cfg(feature = "telemetry")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuarantineReason {
    /// A free-text field exceeded [`MAX_TELEMETRY_TEXT_CHARS`].
    TextTooLong,
    /// `created_at_unix` fell outside [`CLOCK_SKEW_TOLERANCE_SECS`] of the caller's clock — a
    /// device-clock problem, not a data problem, and unfixable by retrying.
    ImplausibleTimestamp,
    /// A field the contract requires to be non-empty was empty — for text diffs, `user_final`:
    /// a correction with no final text is unusable training signal, and a compatible backend
    /// refuses the whole batch over it
    /// (`tinycut_core_domain::golden::ERROR_USER_FINAL_EMPTY`). Reachable from a real gesture: a
    /// creator who deletes every word of a cue produces exactly that row.
    EmptyRequiredField,
    /// A text-diff row's `audio_clip_ref` is an absolute `http://` or `https://` URL — the handle
    /// is supposed to stay an opaque pointer into the user's own library, and a compatible
    /// backend refuses the whole batch over a URL-shaped one
    /// (`tinycut_core_domain::golden::ERROR_AUDIO_CLIP_REF_URL`). Reachable from a hand-edited
    /// project file or a corrupted local row, never from a healthy client.
    UrlShapedClipRef,
}

#[cfg(feature = "telemetry")]
impl<T> QuarantinedBatch<T> {
    /// `true` when nothing was held back and `sendable` is the batch the caller started with.
    pub fn nothing_held_back(&self) -> bool {
        self.held_back.is_empty()
    }
}

/// Cuts a text-diff batch down to the rows `POST /v1/telemetry/text-diffs` will accept, holding
/// back every row a **published** rule would refuse.
///
/// The batch-level bounds are [`split_text_diff_batch`]'s job; this is the per-row one. Four
/// published rules refuse a row, and each refuses the **whole batch** non-retryably, so sending a
/// batch that carries one costs every healthy row in the group with it:
///
/// * a `raw_asr`, `llm_draft` or `user_final` over [`MAX_TELEMETRY_TEXT_CHARS`] characters;
/// * an empty (or whitespace-only) `user_final` — a correction with no final text is unusable
///   training signal, and the refusal behind it is published as
///   [`ERROR_USER_FINAL_EMPTY`](tinycut_core_domain::golden::ERROR_USER_FINAL_EMPTY);
/// * an `audio_clip_ref` that is an absolute `http://` or `https://` URL — the handle is supposed
///   to stay opaque, and the refusal behind it is published as
///   [`ERROR_AUDIO_CLIP_REF_URL`](tinycut_core_domain::golden::ERROR_AUDIO_CLIP_REF_URL);
/// * a `created_at_unix` outside [`CLOCK_SKEW_TOLERANCE_SECS`] of `now_unix`, through
///   [`telemetry_stamp_violation`] — the same rule the label-correction rows are judged by, and the
///   only one of the four that needs a clock, which is why this function takes `now_unix` and
///   [`text_diff_unsendable_rows`] does not.
///
/// Because a queue drain resubmits what it could not send, one such row holds its group hostage
/// permanently: quarantining it first is what lets the rest drain while the row stays queued and
/// named instead of being silently dropped. `reasons` names which rule(s) actually fired, so the
/// report can tell the user "a queued row has no final text" instead of blaming the length bound,
/// or "your clock is wrong" instead of either.
///
/// A row stamped `0` is **unstamped**, not wrong, and stays sendable: those are the rows a queue
/// built by a pre-stamp build holds, and refusing them would stall every such install's text-diff
/// sync on upgrade. See [`telemetry_stamp_violation`].
///
/// Pair the two: quarantine first, then split what is left, so a drain neither poisons its group
/// nor overshoots the wire bounds.
#[cfg(feature = "telemetry")]
pub fn quarantine_text_diff_batch(
    batch: &TextDiffTelemetryBatch,
    now_unix: u64,
) -> QuarantinedBatch<TextDiffTelemetryBatch> {
    // `text_diff_unsendable_rows` covers the two rules that need no clock; the stamp rule is run
    // alongside it, per row, against the instant the caller supplies. One merged, ordered set, so
    // a row that breaks two rules is still reported once.
    let mut held_back = text_diff_unsendable_rows(batch);
    held_back.extend(
        batch
            .corrections
            .iter()
            .enumerate()
            .filter(|(_, diff)| telemetry_stamp_violation(diff.created_at_unix, now_unix).is_some())
            .map(|(index, _)| index),
    );
    held_back.sort_unstable();
    held_back.dedup();
    let reasons =
        if held_back.is_empty() {
            Vec::new()
        } else {
            let mut reasons = Vec::new();
            if batch.corrections.iter().enumerate().any(|(index, diff)| {
                held_back.contains(&index) && diff.user_final.trim().is_empty()
            }) {
                reasons.push(QuarantineReason::EmptyRequiredField);
            }
            if batch.corrections.iter().enumerate().any(|(index, diff)| {
                held_back.contains(&index)
                    && diff
                        .audio_clip_ref
                        .as_deref()
                        .is_some_and(|reference| audio_clip_ref_violation(reference).is_some())
            }) {
                reasons.push(QuarantineReason::UrlShapedClipRef);
            }
            if batch.corrections.iter().enumerate().any(|(index, diff)| {
                held_back.contains(&index)
                    && (!telemetry_text_within_bound(&diff.raw_asr)
                        || diff
                            .llm_draft
                            .as_deref()
                            .is_some_and(|draft| !telemetry_text_within_bound(draft))
                        || !telemetry_text_within_bound(&diff.user_final))
            }) {
                reasons.push(QuarantineReason::TextTooLong);
            }
            if batch.corrections.iter().enumerate().any(|(index, diff)| {
                held_back.contains(&index)
                    && telemetry_stamp_violation(diff.created_at_unix, now_unix).is_some()
            }) {
                reasons.push(QuarantineReason::ImplausibleTimestamp);
            }
            reasons
        };
    QuarantinedBatch {
        sendable: TextDiffTelemetryBatch {
            corrections: batch
                .corrections
                .iter()
                .enumerate()
                .filter(|(index, _)| !held_back.contains(index))
                .map(|(_, correction)| correction.clone())
                .collect(),
            ..batch.clone()
        },
        held_back,
        reasons,
    }
}

/// [`quarantine_text_diff_batch`] for `POST /v1/telemetry/label-corrections`.
///
/// Also checks [`CLOCK_SKEW_TOLERANCE_SECS`], which is the bound that condemns a whole queue at
/// once: a device whose clock is off fails every row, so a drain that quarantines first holds the
/// batch back and can report the real problem instead of submitting rows the server refuses
/// forever. `now_unix` is the caller's current Unix time in seconds, passed in rather than read
/// from a clock so the cut stays deterministic and testable.
#[cfg(feature = "telemetry")]
pub fn quarantine_label_correction_batch(
    batch: &LabelCorrectionTelemetryBatch,
    now_unix: u64,
) -> QuarantinedBatch<LabelCorrectionTelemetryBatch> {
    let held_back = label_correction_unsendable_rows(batch, now_unix);
    let reasons = if held_back.is_empty() {
        Vec::new()
    } else {
        let mut reasons = Vec::new();
        if batch
            .corrections
            .iter()
            .enumerate()
            .any(|(index, correction)| {
                held_back.contains(&index)
                    && !telemetry_timestamp_within_bound(correction.created_at_unix, now_unix)
            })
        {
            reasons.push(QuarantineReason::ImplausibleTimestamp);
        }
        if batch
            .corrections
            .iter()
            .enumerate()
            .any(|(index, correction)| {
                held_back.contains(&index)
                    && (correction
                        .machine_text
                        .as_deref()
                        .is_some_and(|text| !telemetry_text_within_bound(text))
                        || correction
                            .user_text
                            .as_deref()
                            .is_some_and(|text| !telemetry_text_within_bound(text)))
            })
        {
            reasons.push(QuarantineReason::TextTooLong);
        }
        reasons
    };
    QuarantinedBatch {
        sendable: LabelCorrectionTelemetryBatch {
            corrections: batch
                .corrections
                .iter()
                .enumerate()
                .filter(|(index, _)| !held_back.contains(index))
                .map(|(_, correction)| correction.clone())
                .collect(),
            ..batch.clone()
        },
        held_back,
        reasons,
    }
}

/// Reads the [`TelemetryIngestReceipt`] of a successful telemetry POST.
///
/// A non-success response becomes the decoded `/v1` envelope via [`rejection_error`]. A success
/// whose body is not the receipt shape — a bare `202`, an empty body, a proxy's own JSON — yields
/// `Ok(None)`: the batch was accepted and only the count is unknown, which is categorically
/// different from `accepted: 0`.
#[cfg(feature = "telemetry")]
async fn ingest_receipt(
    resp: reqwest::Response,
    what: &str,
    url: &str,
) -> DomainResult<Option<TelemetryIngestReceipt>> {
    if !resp.status().is_success() {
        return Err(rejection_error(what, url, resp).await);
    }
    let body = resp
        .bytes()
        .await
        .map_err(|e| DomainError::Inference(format!("{what} receipt failed: {e}")))?;
    Ok(serde_json::from_slice::<TelemetryIngestReceipt>(&body).ok())
}

/// The bounded retry budget the hard-negative upload handshake rides: three attempts with one
/// second between them — the same blip tolerance the Cloud Boost handshake got, because a
/// user-confirmed false-positive report is exactly as easy to lose to a Wi-Fi blip as a job
/// upload is. Both legs (the slot POST and the presigned PUT) are safe to repeat: a repeat only
/// fires when no HTTP answer arrived or the answer invited one, and the presigned PUT is an
/// idempotent overwrite.
#[cfg(feature = "telemetry")]
pub const DEFAULT_HARD_NEGATIVE_ATTEMPTS: usize = 3;

/// The backoff between hard-negative upload retries. See [`DEFAULT_HARD_NEGATIVE_ATTEMPTS`].
#[cfg(feature = "telemetry")]
pub const DEFAULT_HARD_NEGATIVE_RETRY_BACKOFF: Duration = Duration::from_secs(1);

/// Strictly opt-in HTTP client for TinyCut's open `/v1/telemetry/*` contract.
/// Never sends anything unless the caller explicitly invokes it and passes NDA + opt-in checks.
#[cfg(feature = "telemetry")]
#[derive(Debug, Clone)]
pub struct TelemetryClient {
    pub endpoint: ApiEndpointConfig,
    client: reqwest::Client,
    upload_attempts: usize,
    upload_retry_backoff: Duration,
}

#[cfg(feature = "telemetry")]
impl TelemetryClient {
    pub fn new(endpoint: ApiEndpointConfig) -> Self {
        Self {
            endpoint,
            client: build_http_client(),
            upload_attempts: DEFAULT_HARD_NEGATIVE_ATTEMPTS,
            upload_retry_backoff: DEFAULT_HARD_NEGATIVE_RETRY_BACKOFF,
        }
    }

    /// Submits a locally PII-scrubbed subtitle correction batch to `POST /v1/telemetry/text-diffs`.
    ///
    /// The endpoint bounds this request twice — [`MAX_CORRECTIONS_PER_BATCH`] rows **and**
    /// [`MAX_REQUEST_BODY_BYTES`] serialized bytes — and refuses an over-limit batch whole with a
    /// non-retryable code, so pass one through [`split_text_diff_batch`] first when the source is
    /// an unbounded offline queue. The row bound alone is not enough: a maximum-size batch of wide
    /// rows clears the byte ceiling too, and is refused the same way.
    pub async fn submit_text_diff_batch(&self, batch: &TextDiffTelemetryBatch) -> DomainResult<()> {
        self.submit_text_diff_batch_receipt(batch).await.map(|_| ())
    }

    /// [`Self::submit_text_diff_batch`], keeping the server's [`TelemetryIngestReceipt`].
    ///
    /// Returns `Ok(None)` when the endpoint accepted the batch without reporting a count, and for an
    /// empty batch that was never sent. A caller draining an offline queue reads this as "the server
    /// stored [`TelemetryIngestReceipt::accepted_of`] of these rows": delete exactly that many, keep
    /// the rest, and treat `None` as accepted-but-unquantified rather than as zero.
    pub async fn submit_text_diff_batch_receipt(
        &self,
        batch: &TextDiffTelemetryBatch,
    ) -> DomainResult<Option<TelemetryIngestReceipt>> {
        // The published identity rule runs before anything else: a corrupted local id would earn
        // a non-retryable `validation_failed` on this and every other identity-carrying call, and
        // an empty batch would otherwise swallow that fault silently.
        check_anonymous_client_id_bound(&batch.anonymous_client_id)?;
        check_telemetry_metadata_bounds(
            "/v1/telemetry/text-diffs",
            &text_diff_metadata_violations(batch),
        )?;
        if batch.corrections.is_empty() {
            return Ok(None);
        }
        let body = serde_json::to_vec(batch).map_err(|e| {
            DomainError::Inference(format!("failed serializing telemetry batch: {e}"))
        })?;
        let url = self.endpoint.endpoint("/v1/telemetry/text-diffs");
        let resp = with_optional_auth(
            self.client
                .post(&url)
                .header("content-type", "application/json")
                .body(body),
            self.endpoint.auth_token.as_deref(),
        )
        .send()
        .await
        .map_err(|e| DomainError::Inference(format!("telemetry submit request failed: {e}")))?;

        ingest_receipt(resp, "telemetry submit", &url).await
    }

    /// Submits a locally PII-scrubbed manual label-correction batch to
    /// `POST /v1/telemetry/label-corrections`.
    pub async fn submit_label_correction_batch(
        &self,
        batch: &LabelCorrectionTelemetryBatch,
    ) -> DomainResult<()> {
        self.submit_label_correction_batch_receipt(batch)
            .await
            .map(|_| ())
    }

    /// [`Self::submit_label_correction_batch`], keeping the server's [`TelemetryIngestReceipt`]
    /// under the same `None`-means-unquantified rule.
    pub async fn submit_label_correction_batch_receipt(
        &self,
        batch: &LabelCorrectionTelemetryBatch,
    ) -> DomainResult<Option<TelemetryIngestReceipt>> {
        // The published identity rule, same as the text-diff submit: a corrupted local id is a
        // local fault to name here, not a `validation_failed` to meet on the wire.
        check_anonymous_client_id_bound(&batch.anonymous_client_id)?;
        check_telemetry_metadata_bounds(
            "/v1/telemetry/label-corrections",
            &label_correction_metadata_violations(batch),
        )?;
        if batch.corrections.is_empty() {
            return Ok(None);
        }
        let body = serde_json::to_vec(batch).map_err(|e| {
            DomainError::Inference(format!("failed serializing label correction batch: {e}"))
        })?;
        let url = self.endpoint.endpoint("/v1/telemetry/label-corrections");
        let resp = with_optional_auth(
            self.client
                .post(&url)
                .header("content-type", "application/json")
                .body(body),
            self.endpoint.auth_token.as_deref(),
        )
        .send()
        .await
        .map_err(|e| {
            DomainError::Inference(format!("label correction telemetry submit failed: {e}"))
        })?;

        ingest_receipt(resp, "label correction submit", &url).await
    }

    /// Uploads a user-confirmed visual false-positive ("hard negative") crop (`<= 256x256px`)
    /// after verifying opt-in consent and the project's NDA lock.
    ///
    /// The two-leg handshake — `POST /v1/telemetry/vision-negatives` for the slot, then the
    /// presigned `PUT` — rides the bounded retry of
    /// [`DEFAULT_HARD_NEGATIVE_ATTEMPTS`]: a retryable rejection (`service_unavailable`, or a 5xx
    /// from a peer that never spoke `/v1`) or a transport failure before any HTTP answer repeats
    /// within the budget, because a user-confirmed report must not die on one transient blip. A
    /// truncated `201` body repeats too (the slot it described is unreadable). Every other
    /// rejection — `validation_failed`, any 4xx — stays fatal on the first answer, per the same
    /// published policy the Cloud Boost handshake follows.
    pub async fn upload_vision_hard_negative(
        &self,
        user_opted_in: bool,
        project: &Project,
        req: &VisionHardNegativeRequest,
        crop_bytes: &[u8],
        content_type: &str,
    ) -> DomainResult<VisionHardNegativeUploadResponse> {
        project.allow_cloud_or_telemetry()?;
        if !user_opted_in {
            return Err(DomainError::Inference(
                "vision hard-negative telemetry requires explicit user opt-in".into(),
            ));
        }
        // The published identity rule: a corrupted local id is refused here, not by the endpoint's
        // `validation_failed`, so the fault is named before any request leaves the device.
        check_anonymous_client_id_bound(&req.anonymous_client_id)?;
        check_telemetry_metadata_bounds(
            "/v1/telemetry/vision-negatives",
            &vision_hard_negative_metadata_violations(req),
        )?;
        if req.crop_width == 0
            || req.crop_height == 0
            || req.crop_width > MAX_HARD_NEGATIVE_CROP_PX
            || req.crop_height > MAX_HARD_NEGATIVE_CROP_PX
        {
            return Err(DomainError::Inference(format!(
                "hard-negative crop dimensions {}x{} exceed maximum {}x{}px privacy bound",
                req.crop_width,
                req.crop_height,
                MAX_HARD_NEGATIVE_CROP_PX,
                MAX_HARD_NEGATIVE_CROP_PX
            )));
        }

        let body = serde_json::to_vec(req).map_err(|e| {
            DomainError::Inference(format!("failed serializing hard-negative request: {e}"))
        })?;
        let slot_url = self.endpoint.endpoint("/v1/telemetry/vision-negatives");
        // Step 1 (retried): POST the slot request. A *retryable* rejection — `service_unavailable`,
        // or a 5xx from a peer that never spoke `/v1` — means nothing was recorded, so the same
        // request is repeated within a bounded budget instead of losing a user-confirmed report on
        // one transient blip. A transport-level failure (connection reset, refused, or timed out
        // before any HTTP answer) is the same "nothing recorded" blip and rides the same budget;
        // only the final attempt's failure is the upload's failure. Every other rejection stays
        // fatal on the first answer. (Had the server recorded the slot and lost the answer, the
        // upload_url is unrecoverable either way — repeating costs at most the orphan the fatal
        // path would orphan too, and buys a delivered report in the common case the request never
        // arrived.)
        let slot_attempts = self.upload_attempts.max(1);
        let mut attempt = 0usize;
        let slot: VisionHardNegativeUploadResponse = loop {
            attempt += 1;
            if attempt > 1 && self.upload_retry_backoff > Duration::ZERO {
                tokio::time::sleep(self.upload_retry_backoff).await;
            }
            let slot_resp = match with_optional_auth(
                self.client
                    .post(&slot_url)
                    .header("content-type", "application/json")
                    .body(body.clone()),
                self.endpoint.auth_token.as_deref(),
            )
            .send()
            .await
            {
                Ok(resp) => resp,
                Err(e) => {
                    // No HTTP answer ever arrived — a transport blip, not a server decision.
                    if attempt < slot_attempts {
                        continue;
                    }
                    return Err(DomainError::Inference(format!(
                        "hard-negative slot request failed: {e}"
                    )));
                }
            };

            if !slot_resp.status().is_success() {
                let status = slot_resp.status().as_u16();
                let err_body = read_error_body(slot_resp).await;
                let rejection = decode_server_error(status, &err_body);
                if rejection.retryable && attempt < slot_attempts {
                    continue;
                }
                return Err(rejection_domain_error(
                    "hard-negative slot",
                    &slot_url,
                    rejection,
                ));
            }

            let slot_bytes = match slot_resp.bytes().await {
                Ok(bytes) => bytes,
                Err(e) => {
                    // The 201 answer's body never fully arrived — the slot it described is
                    // unreadable, so ask for a fresh one within the budget rather than failing
                    // the report on a half-read response.
                    if attempt < slot_attempts {
                        continue;
                    }
                    return Err(DomainError::Inference(format!(
                        "failed reading slot response: {e}"
                    )));
                }
            };
            match serde_json::from_slice::<VisionHardNegativeUploadResponse>(&slot_bytes) {
                Ok(parsed) => break parsed,
                Err(e) => {
                    return Err(DomainError::Inference(format!(
                        "invalid slot response JSON: {e}"
                    )));
                }
            }
        };

        let upload_url = self.endpoint.resolve_url(&slot.upload_url);
        if !is_safe_transport_url(&upload_url) {
            return Err(DomainError::Inference(format!(
                "refusing hard-negative upload to unsafe URL: {upload_url}"
            )));
        }
        // Step 2 (retried): fill the presigned URL. A presigned PUT is an idempotent overwrite,
        // so the same bounded retry applies: a 5xx from the object store in front of it — or a
        // connection reset mid-upload — must not throw away the slot the control plane just
        // published; the overwrite simply takes the bytes again. The slot is not re-POSTed.
        let put_attempts = self.upload_attempts.max(1);
        let mut put_attempt = 0usize;
        loop {
            put_attempt += 1;
            if put_attempt > 1 && self.upload_retry_backoff > Duration::ZERO {
                tokio::time::sleep(self.upload_retry_backoff).await;
            }
            let put_resp = match self
                .client
                .put(&upload_url)
                .header("content-type", content_type)
                .body(crop_bytes.to_vec())
                .send()
                .await
            {
                Ok(resp) => resp,
                Err(e) => {
                    // Same bounded repeat — and here the PUT is a documented idempotent
                    // overwrite, so repeating is always safe.
                    if put_attempt < put_attempts {
                        continue;
                    }
                    return Err(DomainError::Inference(format!(
                        "hard-negative crop PUT failed: {e}"
                    )));
                }
            };

            if put_resp.status().is_success() {
                return Ok(slot);
            }
            // A presigned object-store `PUT` answers in the store's own vocabulary (S3/R2 XML),
            // never the `/v1` envelope, so this normally decodes to `http_<status>`: a 5xx is the
            // peer's fault and worth one repeat; a 4xx is this request's fault and repeating
            // cannot help.
            let status = put_resp.status().as_u16();
            let err_body = read_error_body(put_resp).await;
            let rejection = decode_server_error(status, &err_body);
            if rejection.retryable && put_attempt < put_attempts {
                continue;
            }
            return Err(rejection_domain_error(
                "hard-negative crop upload",
                &upload_url,
                rejection,
            ));
        }
    }

    /// Invokes Right-to-Erasure (`DELETE /v1/telemetry/me`) for all telemetry tied to
    /// `anonymous_client_id`.
    pub async fn erase_my_telemetry(&self, anonymous_client_id: &str) -> DomainResult<()> {
        self.erase_my_telemetry_receipt(anonymous_client_id)
            .await
            .map(|_| ())
    }

    /// [`Self::erase_my_telemetry`], keeping the server's [`TelemetryErasureResponse`] receipt.
    ///
    /// Returns `Ok(None)` when the endpoint accepted the erasure but did not quantify it: a
    /// `204 No Content`, an empty body, or a body that is not the receipt shape. The erasure ran
    /// either way — only the counts are unknown — so a caller must render `None` as "accepted"
    /// rather than reporting `0 records` as though the server had said so.
    pub async fn erase_my_telemetry_receipt(
        &self,
        anonymous_client_id: &str,
    ) -> DomainResult<Option<TelemetryErasureResponse>> {
        // The published identity rule, not an ad-hoc emptiness check: an erasure presented with a
        // corrupted id would earn the same non-retryable `validation_failed` as any other
        // endpoint, and the user asking to be forgotten must not be told "empty" when the real
        // fault is a length or charset violation.
        check_anonymous_client_id_bound(anonymous_client_id)?;
        let trimmed = anonymous_client_id.trim();
        let url = self.endpoint.endpoint("/v1/telemetry/me");
        let resp = with_optional_auth(
            self.client
                .delete(&url)
                .header(ANONYMOUS_CLIENT_ID_HEADER, trimmed),
            self.endpoint.auth_token.as_deref(),
        )
        .send()
        .await
        .map_err(|e| DomainError::Inference(format!("telemetry erasure request failed: {e}")))?;

        if !resp.status().is_success() {
            return Err(rejection_error("telemetry erasure", &url, resp).await);
        }

        // Read the receipt only after a success status, and never fail an accepted erasure over
        // an unreadable count: the user asked to be forgotten and the server already said yes.
        let body = resp.bytes().await.map_err(|e| {
            DomainError::Inference(format!("telemetry erasure receipt failed: {e}"))
        })?;
        Ok(serde_json::from_slice::<TelemetryErasureResponse>(&body).ok())
    }
}

/// Optional Cloud Boost HTTP/SSE client implementing `InferenceBackend` against any server
/// speaking TinyCut's open `v1` protocol (`core_domain::protocol`).
///
/// Raw 4K source files never leave the user's device: this client builds compact Smart Proxies
/// (48 kbps Opus audio or 720p@12fps video) via `tinycut-media-engine`, uploads them to the
/// server's ephemeral presigned URL, and streams SSE `JobProgressEvent` frames until the final
/// `Transcript` or `Vec<RedactionTrack>` payload arrives.
#[cfg(feature = "cloud-boost")]
#[derive(Debug, Clone)]
pub struct CloudBoostBackend {
    pub endpoint: ApiEndpointConfig,
    pub locale: String,
    client: reqwest::Client,
    sse_limits: SseStreamLimits,
    /// How many times `POST /v1/jobs/cloud-boost` and the presigned proxy `PUT` are attempted
    /// before giving up. Only *retryable* rejections consume an extra attempt; every other
    /// rejection stays fatal on the first answer.
    create_max_attempts: usize,
    /// Pause between those attempts, so a server answering `service_unavailable` is not hammered
    /// in a tight loop.
    create_retry_backoff: Duration,
    /// The caller's locally-persisted anonymous identity, attached to
    /// `POST /v1/jobs/cloud-boost` as [`ANONYMOUS_CLIENT_ID_HEADER`] when known. The control
    /// plane records it as the job's owner, which is what lets `DELETE /v1/telemetry/me` cancel
    /// and fail this identity's in-flight Cloud Boost work on erasure instead of leaving a
    /// worker to infer on a proxy the user just erased. `None` keeps the historical
    /// capability-only behaviour: the job belongs to no identity.
    anonymous_client_id: Option<String>,
}

/// Safety rails for reading one Cloud Boost `text/event-stream` job response.
///
/// The `/v1/jobs/{id}/stream` connection is driven by a *remote* server, so a broken or
/// unresponsive control plane must never be able to grow the client's heap without bound, nor
/// leave the Studio waiting on a job that will never report. Every rail is generous enough for a
/// multi-hour 4K job while still failing a wedged stream with an actionable message.
#[cfg(feature = "cloud-boost")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SseStreamLimits {
    /// Largest number of bytes held for a single still-unfinished SSE frame.
    pub max_frame_bytes: usize,
    /// Largest number of payload-bearing SSE frames one job may produce. SSE keep-alive comments
    /// (`:`-prefixed lines) are dropped without counting, so chatty heartbeats stay free.
    pub max_frames: usize,
    /// How long the stream may stay completely silent before the client treats the connection as
    /// interrupted and consults the job-status endpoint before reconnecting.
    pub idle_timeout: Duration,
    /// Total number of SSE connections one job may use. A transient drop (silence, transport
    /// error, or a close that carried no result) is recoverable: the client checks
    /// `GET /v1/jobs/{id}` and reconnects within this budget instead of failing the whole job.
    /// When that snapshot already reads `succeeded`, the payload is stored server-side, so the
    /// client recovers it directly from `GET /v1/jobs/{id}/result` rather than spending a
    /// reconnect on a frame that may never replay. Protocol violations (a runaway frame, a
    /// rejected stream request) stay fatal regardless.
    pub max_stream_attempts: usize,
    /// Pause before each reconnect so a flapping server is not hammered in a tight loop.
    pub stream_retry_backoff: Duration,
}

#[cfg(feature = "cloud-boost")]
impl Default for SseStreamLimits {
    fn default() -> Self {
        Self {
            max_frame_bytes: 4 * 1024 * 1024,
            max_frames: 4_096,
            idle_timeout: Duration::from_secs(120),
            max_stream_attempts: 3,
            stream_retry_backoff: Duration::from_secs(1),
        }
    }
}

/// Default number of attempts for the Cloud Boost handshake calls (`POST /v1/jobs/cloud-boost`
/// and the presigned proxy `PUT`) when the server answers a *retryable* rejection.
#[cfg(feature = "cloud-boost")]
pub const DEFAULT_CREATE_JOB_ATTEMPTS: usize = 3;

/// Default pause between those attempts.
#[cfg(feature = "cloud-boost")]
pub const DEFAULT_CREATE_JOB_RETRY_BACKOFF: Duration = Duration::from_secs(1);

/// Refuses a Cloud Boost job whose media runs past the published [`MAX_MEDIA_DURATION_MS`] bound.
///
/// Checked *before* the smart proxy is encoded: a proxy build is minutes of ffmpeg work, and the
/// refusal of an over-long job is certain — the `/v1` contract publishes the bound precisely so
/// the client can say "trim the clip" instead of spending the encode to learn it from a
/// `validation_failed` the server was always going to send.
#[cfg(feature = "cloud-boost")]
fn check_media_duration_bound(media_duration_ms: u64) -> DomainResult<()> {
    if media_duration_ms > MAX_MEDIA_DURATION_MS {
        return Err(DomainError::Inference(format!(
            "media duration {media_duration_ms}ms exceeds the Cloud Boost bound of {MAX_MEDIA_DURATION_MS}ms ({}h); trim the clip or process it locally",
            MAX_MEDIA_DURATION_MS / 3_600_000
        )));
    }
    Ok(())
}

/// Refuses a glossary that breaks the published term bounds
/// ([`MAX_GLOSSARY_TERMS`] / [`MAX_GLOSSARY_TERM_CHARS`]) before any handshake call: the
/// server refuses the whole request, so pruning the glossary for this job is the user's only
/// move and they deserve to hear it before the upload, not after.
#[cfg(feature = "cloud-boost")]
fn check_glossary_bound(glossary_terms: &[String]) -> DomainResult<()> {
    if glossary_terms.len() > MAX_GLOSSARY_TERMS {
        return Err(DomainError::Inference(format!(
            "glossary holds {} terms, which exceeds the Cloud Boost bound of {MAX_GLOSSARY_TERMS}; prune the glossary for this job",
            glossary_terms.len()
        )));
    }
    if let Some(index) = glossary_terms
        .iter()
        .position(|term| term.chars().count() > MAX_GLOSSARY_TERM_CHARS)
    {
        return Err(DomainError::Inference(format!(
            "glossary term #{index} exceeds the {MAX_GLOSSARY_TERM_CHARS}-character Cloud Boost bound"
        )));
    }
    Ok(())
}

/// Refuses a handshake whose payload carries an **empty** field, before any encode or upload work.
///
/// The complement of the ceiling checks around it: [`MAX_MEDIA_DURATION_MS`], [`MAX_PROXY_BYTES`],
/// [`MAX_GLOSSARY_TERMS`] and friends judge a value that is too large, while
/// [`cloud_boost_request_violation`] judges one that arrived absent. Both halves are published and
/// the official control plane enforces both, so a client that pre-flights only the ceilings still
/// runs the whole pipeline to earn a refusal it could have named locally.
///
/// Two of the five floors are reachable from ordinary faults rather than hand-edited files, which is
/// what makes them worth gating on. `media_duration_ms == 0` is what a media probe that could not
/// read a duration yields, and `proxy_size_bytes == 0` is what a proxy build that wrote nothing
/// yields — a full disk, an encoder that died on the first frame. Neither is a number a creator
/// typed; both arrive as "the pipeline produced an empty thing", and the server answers with the
/// same non-retryable `validation_failed` it answers a hand-edited request with.
///
/// The refusal names the violation's stable [`reason`](CloudBoostRequestViolation::reason) and
/// carries its published [`description`](CloudBoostRequestViolation::description) — the exact prose
/// the official control plane's envelope uses — so a caller can branch on a machine-matchable
/// identifier and still show the user the contract's own words.
#[cfg(feature = "cloud-boost")]
fn check_cloud_boost_request_floor(req: &CreateCloudBoostJobRequest) -> DomainResult<()> {
    match cloud_boost_request_violation(req) {
        None => Ok(()),
        Some(violation) => Err(DomainError::Inference(format!(
            "refusing to submit an incomplete Cloud Boost request ({}: {}); {}",
            violation.reason(),
            violation.description(),
            floor_remedy(violation)
        ))),
    }
}

/// What a creator can actually do about one refused floor, in their own terms rather than the
/// contract's.
#[cfg(feature = "cloud-boost")]
fn floor_remedy(violation: CloudBoostRequestViolation) -> String {
    match violation {
        CloudBoostRequestViolation::BlankLocale => {
            "set the project locale so the job knows which language to infer".to_string()
        }
        CloudBoostRequestViolation::ZeroMediaDuration => {
            "the media duration could not be measured, so this clip may be unreadable or corrupt"
                .to_string()
        }
        CloudBoostRequestViolation::ZeroProxySize => {
            "the smart proxy build produced no bytes, so the encode failed or the disk is full"
                .to_string()
        }
        CloudBoostRequestViolation::BlankProxyContentType => {
            "the proxy's MIME type is unknown, so the encoder must run locally".to_string()
        }
        // 1-based: a user looking for "term #3" in the glossary editor counts from one.
        CloudBoostRequestViolation::BlankGlossaryTerm(index) => {
            format!(
                "glossary term #{} is empty; fill it in or remove it",
                index + 1
            )
        }
    }
}

/// Stand-in `proxy_size_bytes` for a floor check run **before** the smart proxy is encoded.
///
/// The rule this field answers is "greater than zero", and the real size does not exist yet, so any
/// non-zero stands in and the check judges only the fields a pre-encode gate genuinely knows. The
/// choke point in [`CloudBoostBackend::run_job_with_progress`] re-runs the whole rule against the
/// built request, which is where a proxy that encoded to zero bytes is finally caught.
#[cfg(feature = "cloud-boost")]
const PROXY_SIZE_UNBUILT: u64 = 1;

/// Refuses a smart proxy over the published [`MAX_PROXY_BYTES`] bound before the create
/// handshake: the server would refuse the reservation anyway, and a proxy that large means the
/// offload settings (or the source) are wrong in a way the user should hear about directly.
#[cfg(feature = "cloud-boost")]
fn check_proxy_size_bound(proxy_size_bytes: u64) -> DomainResult<()> {
    if proxy_size_bytes > MAX_PROXY_BYTES {
        return Err(DomainError::Inference(format!(
            "smart proxy is {proxy_size_bytes} bytes, which exceeds the Cloud Boost bound of {MAX_PROXY_BYTES} bytes ({} MiB)",
            MAX_PROXY_BYTES / (1024 * 1024)
        )));
    }
    Ok(())
}

/// Refuses a [`ShieldConfig`] that breaks a published `shield_config` bound before the smart
/// proxy is encoded — the same pre-encode gate as the duration, glossary and proxy-size checks,
/// and for the same reason: the refusal is certain, and a proxy build is minutes of work whose
/// only payoff is learning something the contract already stated.
///
/// The bound is **ceiling-only, by design**. Zero padding is legal and the Studio's own steppers
/// reach it, so this never refuses a creator who chose tight boxes; what it refuses is a value no
/// redactor could have meant. Those values do reach the wire, because `shield_config` is stored in
/// the project and re-read from an untrusted `tinycut-project` file on import: a hand-edited
/// `"spatial_padding_ratio": 1e30` decodes as `f32` without complaint, survives every clamp the
/// settings path applies, and would otherwise be dispatched to a GPU to be honoured.
///
/// The all-detectors-off case is refused only for [`CloudBoostTaskKind::DetectPrivacy`]: there it
/// is a job whose answer is guaranteed empty and indistinguishable from "nothing was found", which
/// costs an upload and a lease to learn. The same config riding another task is ignored by the
/// backend and stays legal here.
#[cfg(feature = "cloud-boost")]
fn check_shield_config_bound(cfg: &ShieldConfig, task: CloudBoostTaskKind) -> DomainResult<()> {
    if let Some(violation) = shield_config_violation(cfg) {
        let bound = match violation {
            ShieldConfigViolation::SpatialPaddingRatio => {
                format!(
                    "a finite ratio within 0.0 and {MAX_SPATIAL_PADDING_RATIO} (got {})",
                    cfg.spatial_padding_ratio
                )
            }
            ShieldConfigViolation::TemporalPaddingFrames => format!(
                "at most {MAX_TEMPORAL_PADDING_FRAMES} frames (got {})",
                cfg.temporal_padding_frames
            ),
            // Unreachable: the detector switches are judged by `shield_config_detects_nothing`,
            // which is task-dependent and checked just below. Kept exhaustive rather than
            // `unreachable!`, so a variant added to the contract cannot turn into a panic here.
            ShieldConfigViolation::NoDetectorEnabled => violation.field().to_string(),
        };
        return Err(DomainError::Inference(format!(
            "redaction config {} is outside the Cloud Boost bound: {bound}",
            violation.field()
        )));
    }
    if task == CloudBoostTaskKind::DetectPrivacy && shield_config_detects_nothing(cfg) {
        return Err(DomainError::Inference(
            "privacy detection has every detector switched off; turn on at least one of plates, faces, screen PII or QR codes".to_string(),
        ));
    }
    Ok(())
}

/// Refuses a locally-persisted anonymous client id that breaks the published identity rule.
///
/// The rule is published (`tinycut_core_domain::anonymous_client_id_violation`) precisely so a
/// client can tell a corrupted local identity — truncated in storage, re-encoded, hand-edited —
/// from a server fault: every identity-carrying endpoint would answer such an id with a
/// non-retryable `validation_failed` that says nothing about which queue, batch, or job the
/// corruption has poisoned. Running the rule before the request leaves the device turns that
/// opaque refusal into an actionable "regenerate your local identity", and spares a Cloud Boost
/// job's minutes-long smart-proxy build for work the control plane was always going to reject.
///
/// The refusal names the violation's stable [`reason`](AnonymousClientIdViolation::reason) and
/// carries its published [`description`](AnonymousClientIdViolation::description), so a caller
/// can branch on a machine-matchable identifier and still show the user the contract's own words.
#[cfg(any(feature = "cloud-boost", feature = "telemetry"))]
fn check_anonymous_client_id_bound(raw: &str) -> DomainResult<()> {
    match anonymous_client_id_violation(raw) {
        None => Ok(()),
        Some(violation) => Err(DomainError::Inference(format!(
            "refusing to present a corrupted anonymous client id ({}: {}); regenerate the local identity before presenting it",
            violation.reason(),
            violation.description(),
        ))),
    }
}

/// Refuses a telemetry batch whose own metadata or labels overran a published bound, naming the
/// field, the bound and — for a row field — the row.
#[cfg(feature = "telemetry")]
fn check_telemetry_metadata_bounds(
    endpoint: &str,
    violations: &[TelemetryFieldViolation],
) -> DomainResult<()> {
    if violations.is_empty() {
        return Ok(());
    }
    let named: Vec<String> = violations
        .iter()
        .map(|violation| match violation.index() {
            Some(index) => format!(
                "{} in row {index} ({} characters)",
                violation.field(),
                violation.chars()
            ),
            None => format!("{} ({} characters)", violation.field(), violation.chars()),
        })
        .collect();
    let plural = named.len() != 1;
    Err(DomainError::Inference(format!(
        "refusing to POST {endpoint}: {} exceed{} the published bound of {} characters; {} this batch would be refused whole and non-retryably, so it must be fixed or truncated before it is sent",
        named.join(", "),
        if plural { "" } else { "s" },
        violations[0].limit(),
        if plural { "these" } else { "it" },
    )))
}

/// Outcome of one `/v1/jobs/{id}/stream` connection attempt.
///
/// A [`Transient`](SseAttempt::Transient) failure means the *connection* broke, not the job:
/// the worker may still be running, so the caller consults `GET /v1/jobs/{id}` and reconnects
/// within the attempt budget. A [`Fatal`](SseAttempt::Fatal) failure is a server protocol
/// violation (runaway frame, rejected stream request, undecodable result) that no reconnect can
/// repair.
#[cfg(feature = "cloud-boost")]
enum SseAttempt<T> {
    Completed(T),
    Transient(DomainError),
    Fatal(DomainError),
}

#[cfg(feature = "cloud-boost")]
impl CloudBoostBackend {
    pub fn new(api_base_url: impl Into<String>, auth_token: Option<String>) -> Self {
        Self {
            endpoint: ApiEndpointConfig::new(api_base_url, auth_token),
            locale: "en-US".into(),
            client: build_http_client(),
            sse_limits: SseStreamLimits::default(),
            create_max_attempts: DEFAULT_CREATE_JOB_ATTEMPTS,
            create_retry_backoff: DEFAULT_CREATE_JOB_RETRY_BACKOFF,
            anonymous_client_id: None,
        }
    }

    pub fn from_env(auth_token: Option<String>) -> Option<Self> {
        ApiEndpointConfig::from_env(auth_token).map(|endpoint| Self {
            endpoint,
            locale: "en-US".into(),
            client: build_http_client(),
            sse_limits: SseStreamLimits::default(),
            create_max_attempts: DEFAULT_CREATE_JOB_ATTEMPTS,
            create_retry_backoff: DEFAULT_CREATE_JOB_RETRY_BACKOFF,
            anonymous_client_id: None,
        })
    }

    pub fn with_locale(mut self, locale: impl Into<String>) -> Self {
        self.locale = locale.into();
        self
    }

    /// Overrides the SSE safety rails (frame size, frame count, idle timeout) applied to
    /// `/v1/jobs/{id}/stream`. Mostly useful for tests and for very large transcripts.
    pub fn with_sse_limits(mut self, limits: SseStreamLimits) -> Self {
        self.sse_limits = limits;
        self
    }

    /// The SSE safety rails this backend applies to `/v1/jobs/{id}/stream`.
    pub fn sse_limits(&self) -> SseStreamLimits {
        self.sse_limits
    }

    /// Overrides the bounded retry applied to the Cloud Boost handshake calls —
    /// `POST /v1/jobs/cloud-boost` and the presigned proxy `PUT {upload_url}`. The retry fires
    /// only when the server invites a repeat: a `service_unavailable` envelope, or a 5xx from a
    /// peer that never spoke `/v1` (a load balancer's empty `502`, an object-store blip). Every
    /// other rejection — `validation_failed`, any 4xx — stays fatal on the first answer, because
    /// repeating a request the server refused cannot help.
    pub fn with_create_job_retry(mut self, max_attempts: usize, backoff: Duration) -> Self {
        self.create_max_attempts = max_attempts;
        self.create_retry_backoff = backoff;
        self
    }

    /// Attaches the caller's anonymous identity to every `POST /v1/jobs/cloud-boost`, sent as
    /// [`ANONYMOUS_CLIENT_ID_HEADER`]. The control plane records it as the job's owner, so a
    /// later `DELETE /v1/telemetry/me` cancels and fails this identity's queued or leased jobs
    /// instead of leaving them running against a proxy the user just erased. A backend without
    /// an identity keeps the historical capability-only behaviour: the `job_id` alone identifies
    /// the job, and erasure cannot find it.
    pub fn with_anonymous_client_id(mut self, anonymous_client_id: impl Into<String>) -> Self {
        self.anonymous_client_id = Some(anonymous_client_id.into());
        self
    }

    /// The anonymous identity this backend attaches to job creation, if any.
    pub fn anonymous_client_id(&self) -> Option<&str> {
        self.anonymous_client_id.as_deref()
    }

    /// Checks server liveness via `GET /health`.
    pub async fn health_check(&self) -> DomainResult<bool> {
        let url = self.endpoint.endpoint("/health");
        let resp = with_optional_auth(self.client.get(&url), self.endpoint.auth_token.as_deref())
            .send()
            .await
            .map_err(|e| DomainError::Inference(format!("health check {url} failed: {e}")))?;
        Ok(resp.status().is_success())
    }

    /// Fetches the remote OTA model catalog via `GET /v1/models/manifest`.
    pub async fn fetch_model_manifest(&self) -> DomainResult<ModelManifestResponse> {
        let url = self.endpoint.endpoint("/v1/models/manifest");
        let resp = with_optional_auth(self.client.get(&url), self.endpoint.auth_token.as_deref())
            .send()
            .await
            .map_err(|e| DomainError::Inference(format!("manifest request {url} failed: {e}")))?;

        if !resp.status().is_success() {
            return Err(rejection_error("manifest endpoint", &url, resp).await);
        }
        let bytes = read_json_body_capped(resp, MAX_MANIFEST_BYTES, "manifest").await?;
        let manifest: ModelManifestResponse = serde_json::from_slice(&bytes)
            .map_err(|e| DomainError::Inference(format!("invalid model manifest JSON: {e}")))?;
        // The published artifact-safety rule (HTTPS or loopback HTTP, well-formed digests) runs
        // here too, not only in the model-hub fetch path, so no manifest a backend serves can
        // hand a downloader a URL this client would otherwise refuse — the two paths enforce
        // one rule, from one source of truth.
        validate_model_manifest(&manifest)
            .map_err(|e| DomainError::Inference(format!("model manifest rejected: {e}")))?;
        Ok(manifest)
    }

    /// Fetches the point-in-time status of a Cloud Boost job via `GET /v1/jobs/{job_id}`.
    ///
    /// Use this to recover a job whose SSE stream was dropped, an app that restarted mid-job, or
    /// a job another device started: the `job_id` from [`CreateCloudBoostJobResponse`] (or a
    /// persisted one) is enough to learn `stage`, `percent`, the terminal `status`, and any
    /// `error` without re-running the job. A well-formed but unknown id is `job_not_found`; the
    /// server validates the id, so this never needs a client-side UUID check.
    ///
    /// The [`PROTOCOL_VERSION_HEADER`] gate applies here too, so a version-drifted backend is
    /// refused on the recovery path exactly as it is on the handshake and the stream.
    pub async fn fetch_job_status(&self, job_id: Uuid) -> DomainResult<CloudBoostJobStatus> {
        let url = self.endpoint.endpoint(&format!("/v1/jobs/{job_id}"));
        let resp = with_optional_auth(self.client.get(&url), self.endpoint.auth_token.as_deref())
            .send()
            .await
            .map_err(|e| DomainError::Inference(format!("job status request {url} failed: {e}")))?;

        // The same protocol gate as the handshake, on the one call a client makes precisely when it
        // is recovering a job it did not start. Without it a `v2` backend's differently-shaped
        // snapshot surfaces as an opaque "invalid job status JSON" — the exact confusion the gate
        // exists to prevent — and the reconnect loop above would report a protocol problem as a
        // transient stream failure and keep retrying it.
        if let Some(version) = protocol_version_mismatch(resp.headers()) {
            return Err(DomainError::Inference(format!(
                "cloud boost backend {url} speaks /v1 protocol {version}, but this client implements {PROTOCOL_VERSION}; refusing to read the status of job {job_id} from it"
            )));
        }

        if !resp.status().is_success() {
            return Err(rejection_error("job status endpoint", &url, resp).await);
        }
        let bytes = read_json_body_capped(resp, MAX_JOB_STATUS_BYTES, "job status").await?;
        serde_json::from_slice(&bytes)
            .map_err(|e| DomainError::Inference(format!("invalid job status JSON: {e}")))
    }

    /// Stops a Cloud Boost job the caller no longer wants via `DELETE /v1/jobs/{job_id}`, and
    /// reports what the backend actually stopped.
    ///
    /// The lifecycle's missing verb. Before it, the only way to stop a job was
    /// [`Self::erase_my_telemetry`], which is the wrong tool: erasure deletes *every* telemetry row
    /// for the identity and retires the id, so a user who abandoned one job could not cancel just
    /// that job without also destroying their opt-in history. Leaving a job running instead costs
    /// three things a client cannot make up for — a GPU worker still claims the queued job and
    /// infers on a proxy the user gave up on, the ephemeral smart proxy stays in the service's
    /// temp bucket past the moment the user believed it was deleted, and the caller's own UI keeps
    /// showing a job it has no way to stop.
    ///
    /// # Result
    ///
    /// `Ok(Some(receipt))` when the backend answered with the published
    /// [`CloudBoostJobCancellation`] shape; `Ok(None)` when it accepted the cancellation but answered
    /// something this client cannot read (a bare `2xx`, or a body that is not the receipt). `None`
    /// means **cancelled, details unknown** — never "not cancelled", and never a reason to retry,
    /// because the cancel already happened. Use [`CloudBoostJobCancellation::is_terminal`] to assert
    /// the job is really stopped rather than trusting a `2xx`.
    ///
    /// A refusal is an error carrying the usual [`ServerRejection`] code, and each one has a
    /// different meaning worth branching on: `job_not_found` means the job is gone (finished, purged,
    /// or an id this backend never issued) and is effectively already what the caller wanted;
    /// `conflict` with `details.status` means it had already finished — a `succeeded` job still has
    /// its payload at [`Self::fetch_job_result`], so read it rather than retrying; the two identity
    /// codes mean this backend recorded a different owner (or needs the header) and the id alone is
    /// not a cancel capability.
    ///
    /// # Identity
    ///
    /// This backend's [`Self::with_anonymous_client_id`] is attached as
    /// [`ANONYMOUS_CLIENT_ID_HEADER`], mirroring the handshake, so a job created *with* an identity
    /// can be cancelled *with* it. A backend built without one keeps the historical capability-only
    /// behaviour: the `job_id` alone identifies the job.
    ///
    /// The [`PROTOCOL_VERSION_HEADER`] gate applies here as everywhere on this path, so a
    /// version-drifted backend is refused before its body is read.
    pub async fn cancel_job(
        &self,
        job_id: Uuid,
    ) -> DomainResult<Option<CloudBoostJobCancellation>> {
        let url = self.endpoint.endpoint(&format!("/v1/jobs/{job_id}"));
        let mut request = with_optional_auth(
            self.client.delete(&url),
            self.endpoint.auth_token.as_deref(),
        );
        if let Some(id) = self
            .anonymous_client_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            request = request.header(ANONYMOUS_CLIENT_ID_HEADER, id);
        }
        let resp = request.send().await.map_err(|e| {
            DomainError::Inference(format!("cloud boost cancel job {url} failed: {e}"))
        })?;

        // The protocol gate before the body, as on every other job call: a `v2` backend that refuses
        // a cancel for a reason this client cannot phrase must not surface as a decode failure.
        if let Some(version) = protocol_version_mismatch(resp.headers()) {
            return Err(DomainError::Inference(format!(
                "cloud boost backend {url} speaks /v1 protocol {version}, but this client implements {PROTOCOL_VERSION}; refusing to cancel job {job_id} against it"
            )));
        }

        if !resp.status().is_success() {
            return Err(rejection_error("cloud boost cancel job", &url, resp).await);
        }

        // The receipt is optional by design. A self-hosted backend that answers `204 No Content` has
        // still honoured the cancel, and reporting a failure for a succeeded one is worse than not
        // knowing the detail — so anything unparseable decodes to `None` instead of failing the call.
        let bytes = read_json_body_capped(resp, MAX_JOB_CANCELLATION_BYTES, "job cancellation")
            .await
            .ok();
        let Some(bytes) = bytes else {
            return Ok(None);
        };
        let Ok(receipt) = serde_json::from_slice::<CloudBoostJobCancellation>(&bytes) else {
            return Ok(None);
        };
        // A stale or cross-wired backend must not hand back a receipt for a job that was not the one
        // cancelled — the same check `fetch_job_result` makes, for the same reason.
        if receipt.job_id != job_id {
            return Err(DomainError::Inference(format!(
                "cloud boost answered the cancellation of job {} for job {}",
                receipt.job_id, job_id
            )));
        }
        Ok(Some(receipt))
    }

    /// Retrieves the stored payload of a finished Cloud Boost job from
    /// `GET /v1/jobs/{job_id}/result`, without reopening the SSE stream.
    ///
    /// This is the recovery path for the one thing a [`CloudBoostJobStatus`] cannot tell you: *what*
    /// succeeded. The stream is the only channel that ever carried a payload, so a job whose
    /// `result` frame was lost — a connection that dropped right after the worker finished, an app
    /// restart mid-job, a job started on another device, or a self-hosted backend whose payload is
    /// larger than this client's own [`SseStreamLimits::max_frame_bytes`] — would otherwise mean
    /// re-running the job and paying for the GPU work and the upload a second time. The server keeps
    /// the payload, so the client only has to ask.
    ///
    /// Pair it with [`Self::fetch_job_status`]: a `queued` or `processing` job, and a `failed` one,
    /// have no payload yet and are refused with `conflict` in the shared envelope, which
    /// [`decode_server_error`] turns into the usual [`ServerRejection`]. A well-formed but unknown
    /// id is `job_not_found`.
    ///
    /// `T` is the payload shape the task publishes — [`Transcript`] for `transcribe` and
    /// `fix_subtitles`, `Vec<RedactionTrack>` for `detect_privacy`. A backend that answered with a
    /// payload of some other shape is an error naming the job and the task, never a silent empty
    /// result: an empty transcript out of a lost job is exactly the failure this method exists to
    /// avoid.
    ///
    /// The [`PROTOCOL_VERSION_HEADER`] gate applies here as everywhere on this path, so a
    /// version-drifted backend is refused before its body is parsed rather than reported as an
    /// undecodable payload.
    pub async fn fetch_job_result<T>(&self, job_id: Uuid) -> DomainResult<T>
    where
        T: serde::de::DeserializeOwned,
    {
        let url = self.endpoint.endpoint(&cloud_boost_result_path(job_id));
        let resp = with_optional_auth(self.client.get(&url), self.endpoint.auth_token.as_deref())
            .send()
            .await
            .map_err(|e| DomainError::Inference(format!("job result request {url} failed: {e}")))?;

        // The same protocol gate as the status snapshot, for the same reason: this call is made
        // precisely when a client is recovering work it did not (or no longer is) streaming, and a
        // `v2` backend's differently-shaped envelope must not surface as a payload decode failure.
        if let Some(version) = protocol_version_mismatch(resp.headers()) {
            return Err(DomainError::Inference(format!(
                "cloud boost backend {url} speaks /v1 protocol {version}, but this client implements {PROTOCOL_VERSION}; refusing to read the result of job {job_id} from it"
            )));
        }

        if !resp.status().is_success() {
            return Err(rejection_error("job result endpoint", &url, resp).await);
        }
        // The stored payload is the very same JSON the SSE result frame carries, and the stream
        // path caps that frame at `max_frame_bytes` — a payload too large to have arrived over
        // the stream was never deliverable, so the recovery read enforces the same bound here
        // instead of letting a runaway server grow the client's heap on the recovery path.
        let bytes =
            read_json_body_capped(resp, self.sse_limits.max_frame_bytes, "job result").await?;
        let envelope: CloudBoostJobResult = serde_json::from_slice(&bytes)
            .map_err(|e| DomainError::Inference(format!("invalid job result JSON: {e}")))?;

        // A stale or cross-wired backend response must not decode into a plausible-but-wrong payload.
        if envelope.job_id != job_id {
            return Err(DomainError::Inference(format!(
                "cloud boost answered the result of job {} for job {}",
                envelope.job_id, job_id
            )));
        }
        if !envelope.matches_task_payload() {
            return Err(DomainError::Inference(format!(
                "cloud boost job {} reported task {} but its stored payload is not {}",
                job_id,
                envelope.task.as_str(),
                envelope.task.result_payload_hint()
            )));
        }
        envelope.payload::<T>().map_err(DomainError::Inference)
    }

    /// Probes `GET /v1/version` to learn which `/v1` protocol version the configured backend
    /// speaks, so a client can detect a version mismatch before any job or telemetry call.
    ///
    /// A fresh install, a self-hosted server, or a changed `TINYCUT_API_BASE_URL` can all point at
    /// a backend that answers a different contract than this client implements; this is the cheap,
    /// unauthenticated probe that turns "every call fails confusingly" into one clear check. The
    /// server also echoes the version in [`PROTOCOL_VERSION_HEADER`], but the JSON body is the
    /// contract the client parses.
    pub async fn server_version(&self) -> DomainResult<ServerVersionInfo> {
        let url = self.endpoint.endpoint("/v1/version");
        let resp = with_optional_auth(self.client.get(&url), self.endpoint.auth_token.as_deref())
            .send()
            .await
            .map_err(|e| DomainError::Inference(format!("version probe {url} failed: {e}")))?;

        if !resp.status().is_success() {
            return Err(rejection_error("version endpoint", &url, resp).await);
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| DomainError::Inference(format!("failed reading version body: {e}")))?;
        serde_json::from_slice(&bytes)
            .map_err(|e| DomainError::Inference(format!("invalid version JSON: {e}")))
    }

    /// `true` when the configured backend speaks exactly the [`PROTOCOL_VERSION`] this client
    /// implements. Convenience over [`Self::server_version`] for a startup compatibility gate.
    pub async fn is_protocol_compatible(&self) -> DomainResult<bool> {
        Ok(self.server_version().await?.supports(PROTOCOL_VERSION))
    }

    /// Runs Cloud Boost transcription with live SSE `JobProgressEvent` callbacks after verifying
    /// the project's NDA privacy lock.
    pub async fn transcribe_for_project<F>(
        &self,
        project: &Project,
        glossary: &[String],
        on_progress: F,
    ) -> DomainResult<Transcript>
    where
        F: FnMut(JobProgressEvent),
    {
        project.allow_cloud_or_telemetry()?;
        self.transcribe_with_progress(&project.media, glossary, on_progress)
            .await
    }

    /// Runs Cloud Boost visual privacy detection with live SSE `JobProgressEvent` callbacks after
    /// verifying the project's NDA privacy lock.
    pub async fn detect_privacy_for_project<F>(
        &self,
        project: &Project,
        cfg: &ShieldConfig,
        on_progress: F,
    ) -> DomainResult<Vec<RedactionTrack>>
    where
        F: FnMut(JobProgressEvent),
    {
        project.allow_cloud_or_telemetry()?;
        self.detect_privacy_with_progress(&project.media, cfg, on_progress)
            .await
    }

    /// Builds a 48 kbps Opus smart proxy, offloads transcription over `/v1/jobs/cloud-boost`,
    /// and streams SSE progress until the final `Transcript` arrives.
    pub async fn transcribe_with_progress<F>(
        &self,
        media: &MediaRef,
        glossary: &[String],
        on_progress: F,
    ) -> DomainResult<Transcript>
    where
        F: FnMut(JobProgressEvent),
    {
        // Published-bound gate *before* the proxy encode: an over-long job or an over-bound
        // glossary is refused by the server with certainty, so the minutes-long ffmpeg build is
        // never spent to discover it. A corrupted local identity is refused by the same rule, and so
        // is a handshake carrying an empty field — a locale this client never set, or a media
        // duration the probe could not read.
        self.check_anonymous_identity()?;
        check_media_duration_bound(media.duration_ms)?;
        check_glossary_bound(glossary)?;
        check_cloud_boost_request_floor(&CreateCloudBoostJobRequest {
            task: CloudBoostTaskKind::Transcribe,
            locale: self.locale.clone(),
            media_duration_ms: media.duration_ms,
            proxy_content_type: "audio/ogg".into(),
            proxy_size_bytes: PROXY_SIZE_UNBUILT,
            glossary_terms: glossary.to_vec(),
            shield_config: None,
        })?;
        let proxy_bytes =
            FfmpegMediaExtractor::default().build_opus_proxy(media, &AudioProxySpec::default())?;
        let req = CreateCloudBoostJobRequest {
            task: CloudBoostTaskKind::Transcribe,
            locale: self.locale.clone(),
            media_duration_ms: media.duration_ms,
            proxy_content_type: "audio/ogg".into(),
            proxy_size_bytes: proxy_bytes.len() as u64,
            glossary_terms: glossary.to_vec(),
            shield_config: None,
        };
        self.run_job_with_progress(&req, proxy_bytes, on_progress)
            .await
    }

    /// Offloads bilingual subtitle cleanup (`Transcript` JSON) over `/v1/jobs/cloud-boost` and
    /// streams SSE progress until the polished `Transcript` arrives.
    pub async fn fix_subtitles_with_progress<F>(
        &self,
        raw: &Transcript,
        glossary: &[String],
        on_progress: F,
    ) -> DomainResult<Transcript>
    where
        F: FnMut(JobProgressEvent),
    {
        self.check_anonymous_identity()?;
        let payload = serde_json::to_vec(raw)
            .map_err(|e| DomainError::Inference(format!("failed serializing transcript: {e}")))?;
        let duration_ms = raw.segments.iter().map(|s| s.end_ms).max().unwrap_or(0);
        let req = CreateCloudBoostJobRequest {
            task: CloudBoostTaskKind::FixSubtitles,
            locale: if raw.locale.trim().is_empty() {
                self.locale.clone()
            } else {
                raw.locale.clone()
            },
            media_duration_ms: duration_ms,
            proxy_content_type: "application/json".into(),
            proxy_size_bytes: payload.len() as u64,
            glossary_terms: glossary.to_vec(),
            shield_config: None,
        };
        self.run_job_with_progress(&req, payload, on_progress).await
    }

    /// Builds a 720p@12fps video smart proxy, offloads Visual Privacy Shield detection over
    /// `/v1/jobs/cloud-boost`, and streams SSE progress until `Vec<RedactionTrack>` arrives.
    pub async fn detect_privacy_with_progress<F>(
        &self,
        media: &MediaRef,
        cfg: &ShieldConfig,
        on_progress: F,
    ) -> DomainResult<Vec<RedactionTrack>>
    where
        F: FnMut(JobProgressEvent),
    {
        // The same pre-encode gate as transcription (the vision request carries no glossary),
        // plus the one bound only this task can break.
        self.check_anonymous_identity()?;
        check_media_duration_bound(media.duration_ms)?;
        check_shield_config_bound(cfg, CloudBoostTaskKind::DetectPrivacy)?;
        check_cloud_boost_request_floor(&CreateCloudBoostJobRequest {
            task: CloudBoostTaskKind::DetectPrivacy,
            locale: self.locale.clone(),
            media_duration_ms: media.duration_ms,
            proxy_content_type: "video/mp4".into(),
            proxy_size_bytes: PROXY_SIZE_UNBUILT,
            glossary_terms: Vec::new(),
            shield_config: Some(cfg.clone()),
        })?;
        let proxy_bytes = FfmpegMediaExtractor::default()
            .build_vision_proxy(media, &VideoProxySpec::default())?;
        let req = CreateCloudBoostJobRequest {
            task: CloudBoostTaskKind::DetectPrivacy,
            locale: self.locale.clone(),
            media_duration_ms: media.duration_ms,
            proxy_content_type: "video/mp4".into(),
            proxy_size_bytes: proxy_bytes.len() as u64,
            glossary_terms: Vec::new(),
            shield_config: Some(cfg.clone()),
        };
        self.run_job_with_progress(&req, proxy_bytes, on_progress)
            .await
    }

    /// Refuses to present a locally-persisted anonymous identity that breaks the published rule.
    ///
    /// Absent or blank keeps the historical capability-only behaviour (the identity header is
    /// only attached for a non-blank id); a *corrupted* non-blank id is a local fault the user
    /// must fix before any request — and any minutes-long proxy encode — leaves the device.
    fn check_anonymous_identity(&self) -> DomainResult<()> {
        match self.anonymous_client_id.as_deref() {
            Some(id) if !id.trim().is_empty() => check_anonymous_client_id_bound(id),
            _ => Ok(()),
        }
    }

    /// Executes the 3-step open `v1` Smart Proxy Offloading protocol:
    /// 1. `POST /v1/jobs/cloud-boost` -> receives `job_id`, `upload_url`, `stream_path`.
    /// 2. `PUT {upload_url}` -> uploads compressed smart proxy payload.
    /// 3. `GET {stream_path}` -> parses SSE `progress` / `result` / `error` frames.
    pub async fn run_job_with_progress<T, F>(
        &self,
        req: &CreateCloudBoostJobRequest,
        proxy_bytes: Vec<u8>,
        mut on_progress: F,
    ) -> DomainResult<T>
    where
        T: serde::de::DeserializeOwned,
        F: FnMut(JobProgressEvent),
    {
        // The published-bound gate at the one choke point every flow passes through: a request
        // over any contract bound is refused before a byte goes on the wire, so the server's
        // `validation_failed` stays a backstop for misbehaving peers rather than the first
        // answer a user ever sees. The floor rule runs first because the server tests it first:
        // a request carrying both an empty field and an over-bound one is reported as the empty
        // field here, exactly as the control plane reports it.
        check_cloud_boost_request_floor(req)?;
        check_media_duration_bound(req.media_duration_ms)?;
        check_glossary_bound(&req.glossary_terms)?;
        check_proxy_size_bound(req.proxy_size_bytes)?;
        self.check_anonymous_identity()?;
        if let Some(cfg) = &req.shield_config {
            check_shield_config_bound(cfg, req.task)?;
        }

        let create_url = self.endpoint.endpoint("/v1/jobs/cloud-boost");
        let req_body = serde_json::to_vec(req).map_err(|e| {
            DomainError::Inference(format!("failed serializing CloudBoost job request: {e}"))
        })?;

        // Step 1 (retried): POST create job. A *retryable* rejection — `service_unavailable`, or
        // a 5xx from a peer that never spoke `/v1` — means nothing was recorded, so the same
        // request is repeated within a bounded budget instead of failing the user's export on one
        // transient blip. A transport-level failure (connection reset, refused, or timed out
        // before any HTTP answer) is the same "nothing recorded" blip and rides the same budget;
        // only the final attempt's failure is the job's failure. Every other rejection stays fatal
        // on the first answer.
        let create_attempts = self.create_max_attempts.max(1);
        let mut create_job: Option<CreateCloudBoostJobResponse> = None;
        for attempt in 1..=create_attempts {
            if attempt > 1 && self.create_retry_backoff > Duration::ZERO {
                tokio::time::sleep(self.create_retry_backoff).await;
            }
            let mut create_request = with_optional_auth(
                self.client
                    .post(&create_url)
                    .header("content-type", "application/json")
                    .body(req_body.clone()),
                self.endpoint.auth_token.as_deref(),
            );
            // Attribute the job to the caller's anonymous identity when known: the control plane
            // records it as the job's owner, which is what lets `DELETE /v1/telemetry/me` cancel
            // and fail this identity's in-flight work on erasure instead of leaving a worker to
            // infer on a proxy the user just erased. The header rides only this call — the
            // presigned PUT and the SSE stream stay capability-based. Absent or blank: the
            // historical capability-only behaviour, where the `job_id` alone identifies the job.
            if let Some(id) = self
                .anonymous_client_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
            {
                create_request = create_request.header(ANONYMOUS_CLIENT_ID_HEADER, id);
            }
            let create_resp = match create_request.send().await {
                Ok(resp) => resp,
                Err(e) => {
                    // No HTTP answer ever arrived — a transport blip, not a server decision.
                    // Repeat within the bounded budget; on the last attempt the error is the
                    // job's failure. (Had the server recorded the job and lost the answer, the
                    // job_id is unrecoverable either way — repeating costs at most the orphan
                    // the fatal path would orphan too, and buys a working export in the common
                    // case the request never arrived.)
                    if attempt < create_attempts {
                        continue;
                    }
                    return Err(DomainError::Inference(format!(
                        "cloud boost create job {create_url} failed: {e}"
                    )));
                }
            };

            // Protocol gate: a backend that explicitly announces a different `/v1` version is
            // refused before its body is parsed — the mismatch is deterministic, so it is never
            // retried and no smart proxy is uploaded to a contract this client cannot read.
            if let Some(version) = protocol_version_mismatch(create_resp.headers()) {
                return Err(DomainError::Inference(format!(
                    "cloud boost backend {create_url} speaks /v1 protocol {version}, but this client implements {PROTOCOL_VERSION}; refusing to run the job against it"
                )));
            }

            if !create_resp.status().is_success() {
                let status = create_resp.status().as_u16();
                let body = read_error_body(create_resp).await;
                let rejection = decode_server_error(status, &body);
                if rejection.retryable && attempt < create_attempts {
                    continue;
                }
                return Err(rejection_domain_error(
                    "cloud boost create job",
                    &create_url,
                    rejection,
                ));
            }

            let create_bytes = match create_resp.bytes().await {
                Ok(bytes) => bytes,
                Err(e) => {
                    // The 200 answer's body never fully arrived — a transport blip, not a
                    // contract violation. The job may exist server-side, but its job_id is
                    // unrecoverable from a truncated body, so repeat the create within the
                    // budget rather than failing the export on a half-read response.
                    if attempt < create_attempts {
                        continue;
                    }
                    return Err(DomainError::Inference(format!(
                        "failed reading cloud boost job response: {e}"
                    )));
                }
            };
            create_job = Some(serde_json::from_slice(&create_bytes).map_err(|e| {
                DomainError::Inference(format!("invalid CreateCloudBoostJobResponse JSON: {e}"))
            })?);
            break;
        }
        let job = create_job.expect("the loop either returns early or sets the job");

        // Step 2: Upload compact smart proxy to presigned ephemeral upload_url. A presigned PUT
        // is an idempotent overwrite, so the same bounded retry as job creation applies: a 5xx
        // from the object store in front of it — or a connection reset mid-upload — must not
        // throw away a job the control plane just created; the overwrite simply takes the bytes
        // again.
        let upload_url = self.endpoint.resolve_url(&job.upload_url);
        if !is_safe_transport_url(&upload_url) {
            return Err(DomainError::Inference(format!(
                "refusing smart proxy upload to unsafe URL: {upload_url}"
            )));
        }
        let put_attempts = self.create_max_attempts.max(1);
        for attempt in 1..=put_attempts {
            if attempt > 1 && self.create_retry_backoff > Duration::ZERO {
                tokio::time::sleep(self.create_retry_backoff).await;
            }
            let put_resp = match self
                .client
                .put(&upload_url)
                .header("content-type", &req.proxy_content_type)
                .body(proxy_bytes.clone())
                .send()
                .await
            {
                Ok(resp) => resp,
                Err(e) => {
                    // Same bounded repeat as the create POST — and here the PUT is a documented
                    // idempotent overwrite, so repeating a transport-blipped upload can never
                    // duplicate anything: the object store simply takes the bytes again.
                    if attempt < put_attempts {
                        continue;
                    }
                    return Err(DomainError::Inference(format!(
                        "smart proxy upload {upload_url} failed: {e}"
                    )));
                }
            };

            if !put_resp.status().is_success() {
                let status = put_resp.status().as_u16();
                let body = read_error_body(put_resp).await;
                let rejection = decode_server_error(status, &body);
                if rejection.retryable && attempt < put_attempts {
                    continue;
                }
                return Err(rejection_domain_error(
                    "smart proxy upload",
                    &upload_url,
                    rejection,
                ));
            }
            break;
        }

        // Step 3: Stream SSE progress and final JSON result from stream_path.
        // Only attach the Bearer auth_token when stream_url shares the exact origin of endpoint.base_url.
        let stream_url = self.endpoint.resolve_url(&job.stream_path);
        if !is_safe_transport_url(&stream_url) {
            return Err(DomainError::Inference(format!(
                "refusing SSE stream from unsafe URL: {stream_url}"
            )));
        }
        let stream_auth = if is_same_origin(&self.endpoint.base_url, &stream_url) {
            self.endpoint.auth_token.as_deref()
        } else {
            None
        };

        // Step 3 (retried): stream SSE progress and the final JSON result from `stream_path`.
        // A transient drop — a silent worker behind a load balancer, a reset connection, a close
        // that never carried the result — does not kill the job: the server keeps it alive, so the
        // client checks the recoverable `GET /v1/jobs/{id}` snapshot and reconnects within the
        // `max_stream_attempts` budget. When that snapshot already reads `succeeded`, the client
        // skips the reconnect and recovers the stored payload from `GET /v1/jobs/{id}/result`.
        // Protocol violations (runaway frames, a rejected stream request) fail immediately.
        let limits = self.sse_limits;
        let attempts = limits.max_stream_attempts.max(1);
        let mut last_transient: Option<DomainError> = None;

        for attempt in 1..=attempts {
            if attempt > 1 {
                let prior = last_transient
                    .take()
                    .expect("an interruption always precedes a reconnect");
                // Consult the status snapshot first: a job the server has already marked Failed
                // ends here with the server's own explanation, and a snapshot that cannot be read
                // means reconnecting cannot help either.
                match self.fetch_job_status(job.job_id).await {
                    Ok(status) if status.status == CloudBoostJobState::Failed => {
                        return Err(DomainError::Inference(format!(
                            "cloud boost job {} failed: {} (stream attempt {} of {attempts} dropped: {prior})",
                            job.job_id,
                            status.error.unwrap_or_else(|| status.message.clone()),
                            attempt - 1
                        )));
                    }
                    // The stream dropped right after the worker finished: the payload is
                    // already stored server-side, so one non-streaming read of
                    // `GET /v1/jobs/{id}/result` recovers it — instead of gambling the rest of
                    // the budget on a reconnect that may not replay the frame, or replay one
                    // larger than this client's own frame cap.
                    Ok(status) if status.status == CloudBoostJobState::Succeeded => {
                        match self.fetch_job_result::<T>(job.job_id).await {
                            Ok(recovered) => {
                                on_progress(JobProgressEvent {
                                    job_id: job.job_id,
                                    stage: status.stage.clone(),
                                    percent: 100,
                                    message: format!(
                                        "stream dropped after the job finished; recovered the stored result directly (attempt {attempt} of {attempts})",
                                    ),
                                });
                                return Ok(recovered);
                            }
                            // A backend without the result endpoint — or a payload of some
                            // other shape — still gets the ordinary reconnect gamble.
                            Err(recover_err) => {
                                on_progress(JobProgressEvent {
                                    job_id: job.job_id,
                                    stage: status.stage.clone(),
                                    percent: status.percent,
                                    message: format!(
                                        "stream interrupted and the job's stored result could not be read ({recover_err}); reconnecting, attempt {attempt} of {attempts}",
                                    ),
                                });
                            }
                        }
                    }
                    Ok(status) => {
                        on_progress(JobProgressEvent {
                            job_id: job.job_id,
                            stage: status.stage.clone(),
                            percent: status.percent,
                            message: format!(
                                "stream interrupted ({}); reconnecting, attempt {attempt} of {attempts}",
                                status.message
                            ),
                        });
                    }
                    Err(status_err) => {
                        return Err(DomainError::Inference(format!(
                            "{prior}; the job {} status snapshot could not be read either, so the stream is not reopened: {status_err}",
                            job.job_id
                        )));
                    }
                }
                if limits.stream_retry_backoff > Duration::ZERO {
                    tokio::time::sleep(limits.stream_retry_backoff).await;
                }
            }

            match self
                .stream_job_connection::<T, F>(
                    job.job_id,
                    &stream_url,
                    stream_auth,
                    limits,
                    attempt,
                    attempts,
                    &mut on_progress,
                )
                .await
            {
                SseAttempt::Completed(res) => return Ok(res),
                SseAttempt::Transient(e) => last_transient = Some(e),
                SseAttempt::Fatal(e) => return Err(e),
            }
        }

        Err(last_transient.unwrap_or_else(|| {
            DomainError::Inference(format!(
                "cloud boost SSE stream for job {} closed without a result payload",
                job.job_id
            ))
        }))
    }

    /// Opens one `/v1/jobs/{id}/stream` connection and reads it to completion under
    /// [`SseStreamLimits`]. Classifies every failure so the caller can tell a *connection* that
    /// broke (transient: the job may still be running, reconnect within the budget) from a
    /// *protocol* violation (fatal: reconnecting cannot repair it).
    #[allow(clippy::too_many_arguments)]
    async fn stream_job_connection<T, F>(
        &self,
        job_id: Uuid,
        stream_url: &str,
        stream_auth: Option<&str>,
        limits: SseStreamLimits,
        attempt: usize,
        attempts: usize,
        on_progress: &mut F,
    ) -> SseAttempt<T>
    where
        T: serde::de::DeserializeOwned,
        F: FnMut(JobProgressEvent),
    {
        let sse_resp = match with_optional_auth(
            self.client
                .get(stream_url)
                .header("accept", "text/event-stream"),
            stream_auth,
        )
        .send()
        .await
        {
            Ok(resp) => resp,
            Err(e) => {
                return SseAttempt::Transient(DomainError::Inference(format!(
                    "cloud boost SSE stream {stream_url} failed on attempt {attempt} of {attempts}: {e}"
                )));
            }
        };

        // The same protocol gate on the stream itself: a version announced mid-job is a protocol
        // violation no reconnect can repair, so it is fatal rather than transient.
        if let Some(version) = protocol_version_mismatch(sse_resp.headers()) {
            return SseAttempt::Fatal(DomainError::Inference(format!(
                "cloud boost SSE stream {stream_url} speaks /v1 protocol {version}, but this client implements {PROTOCOL_VERSION}"
            )));
        }

        if !sse_resp.status().is_success() {
            return SseAttempt::Fatal(
                rejection_error("cloud boost SSE stream", stream_url, sse_resp).await,
            );
        }

        let mut accumulator = SseFrameAccumulator::default();
        let mut byte_stream = sse_resp.bytes_stream();

        loop {
            // A remote job can stall mid-flight (worker died, a load balancer silently dropped the
            // idle connection). Waiting forever on `next()` would hang the Studio with no way out,
            // so every read is raced against the idle deadline and the connection is treated as
            // interrupted instead.
            let chunk = match tokio::time::timeout(limits.idle_timeout, byte_stream.next()).await {
                Err(_elapsed) => {
                    return SseAttempt::Transient(DomainError::Inference(format!(
                        "cloud boost SSE stream for job {} went silent for {}s on attempt {attempt} of {attempts}",
                        job_id,
                        limits.idle_timeout.as_secs()
                    )));
                }
                Ok(None) => break,
                Ok(Some(Err(e))) => {
                    return SseAttempt::Transient(DomainError::Inference(format!(
                        "SSE stream read error for job {} on attempt {attempt} of {attempts}: {e}",
                        job_id
                    )));
                }
                Ok(Some(Ok(bytes))) => bytes,
            };

            let blocks = match accumulator.push(&chunk, limits) {
                Ok(blocks) => blocks,
                Err(e) => return SseAttempt::Fatal(e),
            };
            for block in blocks {
                let block_text = String::from_utf8_lossy(&block).replace("\r\n", "\n");
                match handle_sse_block::<T, _>(&block_text, on_progress) {
                    Ok(Some(res)) => return SseAttempt::Completed(res),
                    Ok(None) => {}
                    Err(e) => return SseAttempt::Fatal(e),
                }
            }
        }

        let tail = match accumulator.finish(limits) {
            Ok(tail) => tail,
            Err(e) => return SseAttempt::Fatal(e),
        };
        if let Some(tail) = tail {
            match handle_sse_block::<T, _>(&tail, on_progress) {
                Ok(Some(res)) => return SseAttempt::Completed(res),
                Ok(None) => {}
                Err(e) => return SseAttempt::Fatal(e),
            }
        }

        SseAttempt::Transient(DomainError::Inference(format!(
            "cloud boost SSE stream for job {} closed without a result payload on attempt {attempt} of {attempts}",
            job_id
        )))
    }
}

/// Bounded decoder for the `/v1/jobs/{id}/stream` SSE body.
///
/// Retains only the bytes of the frame currently being received, and refuses to grow past
/// [`SseStreamLimits::max_frame_bytes`] or to emit more than [`SseStreamLimits::max_frames`]
/// payload frames for one job, so a misbehaving server cannot exhaust client memory or spin the
/// Studio indefinitely.
#[cfg(feature = "cloud-boost")]
#[derive(Debug, Default)]
pub(crate) struct SseFrameAccumulator {
    buf: Vec<u8>,
    /// True while `buf`'s trailing `\n` stands for a `\r` whose CRLF partner — a leading `\n`
    /// of the next chunk — has not arrived yet. `\r\n` is **one** line terminator per the
    /// WHATWG event-stream spec, so a chunk that ends mid-CRLF must not be folded eagerly:
    /// the `\n` already written for that `\r` must not meet the partner `\n` as a `\n\n`
    /// frame separator, which would cut the frame's `event:` line away from its `data:` line.
    pending_cr: bool,
    payload_frames: usize,
}

#[cfg(feature = "cloud-boost")]
impl SseFrameAccumulator {
    /// Appends `chunk` and returns every frame that is now complete, in arrival order.
    pub(crate) fn push(
        &mut self,
        chunk: &[u8],
        limits: SseStreamLimits,
    ) -> DomainResult<Vec<Vec<u8>>> {
        // An empty read carries no terminator evidence either way; keep waiting.
        if chunk.is_empty() {
            return Ok(Vec::new());
        }
        // Line endings are normalized to `\n` on append so the frame scanner recognizes one
        // separator shape no matter whether the server terminates lines with `\r\n`, `\r`, or
        // `\n` (all legal per the WHATWG event-stream spec).
        let mut chunk = chunk;
        if self.pending_cr {
            // The previous chunk ended with `\r`, whose `\n` is already folded into `buf`. If
            // this chunk opens with `\n`, the two formed one CRLF: consume the partner so it
            // cannot materialize a second `\n` (and a bogus `\n\n` boundary). Otherwise the
            // held `\r` was a complete lone-CR terminator and the chunk is appended as-is.
            self.pending_cr = false;
            if chunk.first() == Some(&b'\n') {
                chunk = &chunk[1..];
            }
        }
        if chunk.last() == Some(&b'\r') {
            // Hold the trailing `\r` back: fold everything before it, write its `\n`, and let
            // the next push decide whether the `\r` was lone or the first half of a CRLF.
            self.buf
                .extend_from_slice(&normalize_sse_line_endings(&chunk[..chunk.len() - 1]));
            self.buf.push(b'\n');
            self.pending_cr = true;
        } else {
            self.buf.extend_from_slice(&normalize_sse_line_endings(chunk));
        }
        let mut frames: Vec<Vec<u8>> = Vec::new();
        while let Some((sep_idx, sep_len)) = find_sse_block_separator(&self.buf) {
            let end = sep_idx + sep_len;
            frames.push(self.buf.drain(..end).collect());
            if sse_block_carries_payload(frames.last().expect("just pushed a frame")) {
                self.payload_frames += 1;
            }
        }
        if self.payload_frames > limits.max_frames {
            self.buf.clear();
            self.pending_cr = false;
            return Err(DomainError::Inference(format!(
                "cloud boost job produced more than {} SSE frames; abandoning the stream",
                limits.max_frames
            )));
        }
        if self.buf.len() > limits.max_frame_bytes {
            let held = self.buf.len();
            self.buf.clear();
            self.pending_cr = false;
            return Err(DomainError::Inference(format!(
                "cloud boost SSE frame exceeded {max} bytes (held {held}); abandoning the stream",
                max = limits.max_frame_bytes
            )));
        }
        Ok(frames)
    }

    /// Returns the trailing frame once the stream ends. A well-behaved server terminates every
    /// frame with a blank line, but a server that closes right after its last `data:` line still
    /// gets its final payload honored.
    pub(crate) fn finish(&mut self, limits: SseStreamLimits) -> DomainResult<Option<String>> {
        if self.buf.is_empty() {
            return Ok(None);
        }
        if self.buf.len() > limits.max_frame_bytes {
            let held = self.buf.len();
            self.buf.clear();
            self.pending_cr = false;
            return Err(DomainError::Inference(format!(
                "cloud boost SSE frame exceeded {max} bytes (held {held}); abandoning the stream",
                max = limits.max_frame_bytes
            )));
        }
        // A held-back trailing `\r` at end of stream was a lone CR: its `\n` is already in
        // `buf`, so the tail needs no further normalization.
        self.pending_cr = false;
        let tail = std::mem::take(&mut self.buf);
        let text = String::from_utf8_lossy(&tail).replace("\r\n", "\n");
        if text.trim().is_empty() {
            return Ok(None);
        }
        Ok(Some(text))
    }
}

/// True when an SSE block carries at least one field line, i.e. it is not a `:`-comment heartbeat.
#[cfg(feature = "cloud-boost")]
fn sse_block_carries_payload(block: &[u8]) -> bool {
    block.split(|b| *b == b'\n').any(|line| {
        let decoded = String::from_utf8_lossy(line);
        let trimmed = decoded.trim_end();
        !trimmed.is_empty() && !trimmed.starts_with(':')
    })
}

/// Locates the first frame terminator (`\n\n`) and its byte length. The accumulator normalizes
/// every line terminator to `\n` on append, so this single LF pair covers all three terminators
/// the event-stream spec allows (`\r\n`, `\r`, `\n`) — including frames closed by `\r\r`,
/// `\r\n\r`, or `\n\r\n`.
#[cfg(feature = "cloud-boost")]
fn find_sse_block_separator(buf: &[u8]) -> Option<(usize, usize)> {
    buf.windows(2)
        .position(|window| window == b"\n\n")
        .map(|sep_idx| (sep_idx, 2))
}

/// Rewrites SSE line terminators (`\r\n`, `\r`, `\n`) to plain `\n` so the frame scanner only
/// ever has to recognize one separator shape. A trailing `\r` must **not** be resolved here:
/// `\r\n` is one terminator, so a chunk ending mid-CRLF only learns the truth from the next
/// chunk's first byte. [`SseFrameAccumulator::push`] holds that `\r` back (folding its `\n`
/// into the buffer and marking `pending_cr`) and consumes the partner `\n` when it arrives.
#[cfg(feature = "cloud-boost")]
fn normalize_sse_line_endings(chunk: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if !chunk.contains(&b'\r') {
        return std::borrow::Cow::Borrowed(chunk);
    }
    let mut out = Vec::with_capacity(chunk.len());
    let mut i = 0usize;
    while i < chunk.len() {
        if chunk[i] != b'\r' {
            out.push(chunk[i]);
            i += 1;
        } else {
            out.push(b'\n');
            i += if chunk.get(i + 1) == Some(&b'\n') { 2 } else { 1 };
        }
    }
    std::borrow::Cow::Owned(out)
}

#[cfg(feature = "cloud-boost")]
fn handle_sse_block<T, F>(block: &str, on_progress: &mut F) -> DomainResult<Option<T>>
where
    T: serde::de::DeserializeOwned,
    F: FnMut(JobProgressEvent),
{
    let mut event_name: Option<&str> = None;
    let mut data_lines: Vec<&str> = Vec::new();

    for line in block.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() || trimmed.starts_with(':') {
            continue;
        }
        if let Some(ev) = trimmed.strip_prefix("event:") {
            event_name = Some(ev.trim());
        } else if let Some(d) = trimmed.strip_prefix("data:") {
            data_lines.push(d.strip_prefix(' ').unwrap_or(d));
        }
    }

    if data_lines.is_empty() {
        return Ok(None);
    }
    let data = data_lines.join("\n");

    match event_name {
        Some("progress") => {
            if let Ok(progress) = serde_json::from_str::<JobProgressEvent>(&data) {
                on_progress(progress);
            }
            Ok(None)
        }
        Some("error") => Err(DomainError::Inference(format!(
            "cloud boost remote error: {data}"
        ))),
        Some("result") | Some("done") | Some("complete") => {
            let parsed = serde_json::from_str::<T>(&data).map_err(|e| {
                DomainError::Inference(format!("failed parsing cloud boost result payload: {e}"))
            })?;
            Ok(Some(parsed))
        }
        _ => {
            if let Ok(progress) = serde_json::from_str::<JobProgressEvent>(&data) {
                on_progress(progress);
                return Ok(None);
            }
            if let Ok(parsed) = serde_json::from_str::<T>(&data) {
                return Ok(Some(parsed));
            }
            Ok(None)
        }
    }
}

#[cfg(feature = "cloud-boost")]
#[async_trait]
impl InferenceBackend for CloudBoostBackend {
    async fn transcribe(&self, media: &MediaRef, glossary: &[String]) -> DomainResult<Transcript> {
        self.transcribe_with_progress(media, glossary, |_| {}).await
    }

    async fn fix_subtitles(
        &self,
        raw: &Transcript,
        glossary: &[String],
    ) -> DomainResult<Transcript> {
        self.fix_subtitles_with_progress(raw, glossary, |_| {})
            .await
    }

    async fn detect_privacy(
        &self,
        media: &MediaRef,
        cfg: &ShieldConfig,
    ) -> DomainResult<Vec<RedactionTrack>> {
        self.detect_privacy_with_progress(media, cfg, |_| {}).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Only the cloud-boost and telemetry paths build projects; edit diffs are telemetry-only.
    // An air-gapped build compiles neither, so the helper and imports stay out of its way.
    #[cfg(feature = "telemetry")]
    use tinycut_core_domain::EditType;
    #[cfg(any(feature = "cloud-boost", feature = "telemetry"))]
    use tinycut_core_domain::{InferenceMode, MediaRef};
    use uuid::Uuid;

    #[cfg(any(feature = "cloud-boost", feature = "telemetry"))]
    fn sample_project(is_nda_private: bool) -> Project {
        Project {
            id: Uuid::new_v4(),
            title: "Demo".into(),
            media: MediaRef {
                id: Uuid::new_v4(),
                path: "/tmp/demo.mp4".into(),
                duration_ms: 10_000,
                width: 1920,
                height: 1080,
                fps: 30.0,
            },
            is_nda_private,
            inference_mode: InferenceMode::Local,
            locale: "vi-VN".into(),
            content_domain: Some("tech".into()),
        }
    }

    #[test]
    fn scrubs_emails_phones_urls_and_keys() {
        let raw = "Liên hệ test@example.com hoặc 0912345678 xem https://secret.vn key sk-1234567890abcdef";
        let scrubbed = scrub_pii(raw);
        assert_eq!(
            scrubbed,
            "Liên hệ [REDACTED_EMAIL] hoặc [REDACTED_NUMBER] xem [REDACTED_URL] key [REDACTED_KEY]"
        );

        // Spaced Vietnamese phone numbers, +84 numbers, cards, and other secret tokens must also be redacted
        // while ordinary small numbers (years, counts) remain intact.
        let spaced = "Năm 2026 gọi 0901 234 567 hoặc +84 90 123 4567 dùng token ghp_abcdef123456";
        assert_eq!(
            scrub_pii(spaced),
            "Năm 2026 gọi [REDACTED_NUMBER] hoặc [REDACTED_NUMBER] dùng token [REDACTED_KEY]"
        );

        // Quoted/punctuated phones, key=value secrets, uppercase URLs, and markdown links must be scrubbed.
        let edge_cases = r#"Gọi "0901 234 567" hoặc 0901 234 567! Xem HTTPS://secret.vn và [doc](https://private.vn/a) với token=sk-1234567890abcdef và 'ghp_xyz987654'"#;
        let scrubbed_edge = scrub_pii(edge_cases);
        assert!(!scrubbed_edge.contains("0901"));
        assert!(!scrubbed_edge.contains("234"));
        assert!(!scrubbed_edge.contains("secret.vn"));
        assert!(!scrubbed_edge.contains("private.vn"));
        assert!(!scrubbed_edge.contains("sk-1234567890abcdef"));
        assert!(!scrubbed_edge.contains("ghp_xyz987654"));
        assert!(scrubbed_edge.contains("token=[REDACTED_KEY]"));
    }

    #[test]
    fn scrubs_spoken_digit_by_digit_numbers() {
        // A read-aloud phone number collapses to one marker, matching the detector that flags it.
        assert_eq!(
            scrub_pii("my number is zero nine one two triple four five six seven eight nine"),
            "my number is [REDACTED_NUMBER]"
        );

        // "double"/"triple" repetitions and a spoken "+" dial-in are consumed with the run.
        assert_eq!(
            scrub_pii("call plus one four one five five five one two three four now"),
            "call [REDACTED_NUMBER] now"
        );
        assert_eq!(
            scrub_pii("card double oh nine one two three four five six seven please"),
            "card [REDACTED_NUMBER] please"
        );

        // A spoken separator does not break the run, and punctuation on the last word is kept.
        assert_eq!(
            scrub_pii("read zero nine dash one two separator three four five six seven eight"),
            "read [REDACTED_NUMBER]"
        );

        // A spoken "pause" the dictating reader drops in mid-number does not break the run either,
        // matching the client-side detector's `SPOKEN_RUN_SEPARATORS` (regression: a read-aloud
        // number punctuated with "pause" used to escape the scrubber in two halves of <9 digits).
        assert_eq!(
            scrub_pii("read zero nine one two pause three four five six seven eight"),
            "read [REDACTED_NUMBER]"
        );
        assert_eq!(
            scrub_pii("the code is double oh nine dash pause one two three four five six seven"),
            "the code is [REDACTED_NUMBER]"
        );

        // A dictation next to a written number scrubs both, each as its own span.
        assert_eq!(
            scrub_pii("zero zero zero one two three four five six seven or 0912345678"),
            "[REDACTED_NUMBER] or [REDACTED_NUMBER]"
        );

        // Short runs and ordinary sentences survive untouched.
        for safe in [
            "I counted one two three items",
            "oh no the double oh is gone",
            "plus minus equals zero",
            "double check the separator",
            "please pause the recording",
            "one two pause three",
        ] {
            assert_eq!(scrub_pii(safe), safe, "must not scrub: {safe}");
        }
    }

    #[test]
    fn scrubs_spoken_email_addresses() {
        // An address read word by word collapses to one marker, matching the detector that flags it.
        assert_eq!(
            scrub_pii("reach me john dot doe at gmail dot com please"),
            "reach me [REDACTED_EMAIL] please"
        );

        // A dictation that ENDS on its own TLD scrubs too (regression: the scan used to abort
        // with `tokens.get(i)?` once it consumed the final token, so "… at gmail dot com" at the
        // end of the text — the most natural way to say an address — rode through as prose
        // while the client-side detector and the TypeScript mirror both flagged it).
        assert_eq!(
            scrub_pii("reach me john dot doe at gmail dot com"),
            "reach me [REDACTED_EMAIL]"
        );
        assert_eq!(
            scrub_pii("john dot doe at gmail dot com"),
            "[REDACTED_EMAIL]"
        );
        assert_eq!(
            scrub_pii("my address is john_doe_at_gmail_dot_com"),
            "my address is [REDACTED_EMAIL]"
        );
        // Terminal punctuation after the TLD does not hide the run either: delimiters are
        // trimmed off every token before matching.
        assert_eq!(
            scrub_pii("reach me john dot doe at gmail dot com."),
            "reach me [REDACTED_EMAIL]"
        );
        assert_eq!(
            scrub_pii("reach me john dot doe at gmail dot com, ok?"),
            "reach me [REDACTED_EMAIL] ok?"
        );

        // Underscore-joined runs some ASR engines emit are split onto word boundaries first.
        assert_eq!(
            scrub_pii("email john_doe_at_gmail_dot_com ok"),
            "email [REDACTED_EMAIL] ok"
        );
        assert_eq!(
            scrub_pii("write john_dot_doe_at_gmail_dot_com now"),
            "write [REDACTED_EMAIL] now"
        );

        // An ASR engine that writes a read-aloud domain with a literal dot ("… at gmail.com") is
        // the written equivalent of the spoken "… at gmail dot com" and must scrub too, or the
        // address leaks into telemetry. Multi-label written domains qualify as well, and a
        // dotted domain whose final segment is a known TLD is the only thing that counts.
        assert_eq!(
            scrub_pii("reach me john dot doe at gmail.com"),
            "reach me [REDACTED_EMAIL]"
        );
        assert_eq!(scrub_pii("john_doe_at_gmail.com"), "[REDACTED_EMAIL]");
        assert_eq!(scrub_pii("contact at info.tinycut.dev"), "[REDACTED_EMAIL]");
        // Decimals, versions and unknown dotted TLDs are not addresses: the TLD guard still
        // does its job for the written form, so "at 12.25" and "at tinycut.co.zzzz" survive.
        for safe in ["read it at 12.25 pm", "i at tinycut.co.zzzz", "the version is 1.2"] {
            assert_eq!(scrub_pii(safe), safe, "must not scrub: {safe}");
        }

        // Matching is case-insensitive, and a written address next to a spoken one scrubs both.
        assert_eq!(
            scrub_pii("John Dot Doe At Gmail Dot Com or me@tinycut.dev"),
            "[REDACTED_EMAIL] or [REDACTED_EMAIL]"
        );

        // A spoken email and a spoken digit dictation in one line each collapse to their own marker.
        assert_eq!(
            scrub_pii(
                "write to john dot doe at gmail dot com or call zero nine one two triple four five six seven eight nine"
            ),
            "write to [REDACTED_EMAIL] or call [REDACTED_NUMBER]"
        );

        // Ordinary sentences and unknown TLDs survive untouched (the TLD guard does its job).
        for safe in [
            "meet at the office",
            "dropped at five dot five dollars",
            "john dot doe at gmail dot zzzz",
            "my_var_name and other_words stay",
            "the office at corner dot",
        ] {
            assert_eq!(scrub_pii(safe), safe, "must not scrub: {safe}");
        }
    }

    #[test]
    fn scrubs_pem_private_key_blocks_end_to_end() {
        // A complete multi-line PEM block collapses to one marker: no base64 line survives.
        let paste = "here is the key\n-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAxq\n7v3Rt9Lm0PwQ2Za1\n-----END RSA PRIVATE KEY-----\nafter the key";
        assert_eq!(
            scrub_pii(paste),
            "here is the key [REDACTED_KEY] after the key"
        );

        // A truncated paste (no END marker) still carries secret material, so the tail is redacted too.
        let truncated = "key start -----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\nG1tYWxlZmljdGlvbnM=";
        assert_eq!(scrub_pii(truncated), "key start [REDACTED_KEY]");

        // A one-line marker with no key body under it is replaced alone, keeping the sentence.
        assert_eq!(
            scrub_pii("the file starts with -----BEGIN PRIVATE KEY----- and stays valid"),
            "the file starts with [REDACTED_KEY] and stays valid"
        );

        // Certificates and public keys are not secrets and must survive untouched.
        let cert = scrub_pii(
            "-----BEGIN CERTIFICATE-----\nMIIDdzCCAl\n2CFjky6\n-----END CERTIFICATE-----",
        );
        assert!(!cert.contains("[REDACTED"));
        assert!(cert.contains("CERTIFICATE"));
        assert!(cert.contains("BEGIN"));

        // A real certificate wraps a digit-dense base64 body: 10 of the 64 base64 characters are
        // digits, so a wrapped line routinely carries 9+ digits and used to trip the bare-number
        // scrubber, collapsing the body to `[REDACTED_NUMBER]`. `redact_armored_private_keys`
        // preserves certificates and public keys on purpose, so the body must survive verbatim.
        let cert_body = "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA1234567890";
        let cert_digits = scrub_pii(&format!(
            "-----BEGIN CERTIFICATE-----\n{cert_body}\n-----END CERTIFICATE-----"
        ));
        assert!(
            !cert_digits.contains("[REDACTED"),
            "a public certificate body must not be scrubbed as a number: {cert_digits}"
        );
        assert!(
            cert_digits.contains(cert_body),
            "the certificate base64 body must survive verbatim: {cert_digits}"
        );
        assert!(cert_digits.contains("BEGIN"));

        // A digit-dense public-key body is preserved the same way.
        let pubkey = scrub_pii(
            "-----BEGIN PUBLIC KEY-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA987654321\n-----END PUBLIC KEY-----",
        );
        assert!(
            !pubkey.contains("[REDACTED"),
            "a public key body must not be scrubbed as a number: {pubkey}"
        );
        assert!(pubkey.contains("BEGIN"));

        // Regression guard: a bare run of 9+ digits (phone, card, CCCD) is still a number and must
        // still be scrubbed — the base64 exemption only covers letter-bearing armor bodies.
        assert_eq!(
            scrub_pii("call 1234567890123456 now"),
            "call [REDACTED_NUMBER] now"
        );
    }

    #[test]
    fn scrubs_jwts_credential_assignments_and_credential_urls() {
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NSIsIm5hbWUiOiJKb2huIn0.SflKxwRJSMeKKF2QT4fwpM";
        assert_eq!(
            scrub_pii(&format!("bearer {jwt} expired")),
            "bearer [REDACTED_TOKEN] expired"
        );

        // `=` glued, `:` spaced, and ` = ` spaced variants all redact the value only.
        assert_eq!(
            scrub_pii("password=hunter2 and api_key: abc12345 and pwd = Sup3rS3cret done"),
            "password=[REDACTED_KEY] and api_key=[REDACTED_KEY] and pwd=[REDACTED_KEY] done"
        );

        // Masked placeholders and prose mentions of a label are left intact.
        assert_eq!(scrub_pii("password: ******"), "password: ******");
        assert_eq!(
            scrub_pii("ask them for the password to log in"),
            "ask them for the password to log in"
        );

        // The glued-colon single-token pair (`password:hunter2`, `api_key:sk-...`) is the shape
        // a log line or config paste carries; it must redact like every other assignment form.
        assert_eq!(
            scrub_pii("config api_key:sk-proj-abcdefghijklmnop and password:hunter2 saved"),
            "config api_key=[REDACTED_KEY] and password=[REDACTED_KEY] saved"
        );

        // Colon splitting never touches URLs (their `scheme:` is not a credential key) or
        // ordinary colon prose around a non-credential label.
        assert_eq!(
            scrub_pii("visit postgres://admin:s3cret@db.internal:5432/analytics at 10:30"),
            "visit [REDACTED_URL] at 10:30"
        );
        assert_eq!(
            scrub_pii("note:the meeting starts at noon"),
            "note:the meeting starts at noon"
        );
        assert_eq!(scrub_pii("password:"), "password:");

        // Connection strings with userinfo credentials scrub as URLs, not as vague emails.
        assert_eq!(
            scrub_pii("connect postgres://admin:s3cret@db.internal:5432/analytics now"),
            "connect [REDACTED_URL] now"
        );
        // Plain URLs and passwordless userinfo keep their existing behaviour.
        assert_eq!(
            scrub_pii("see https://user@site.com/docs"),
            "see [REDACTED_URL]"
        );
    }

    #[test]
    fn scrub_pii_glued_colon_values_under_any_key() {
        // The on-screen classifier splits OCR text on `=`/`:` and flags a JWT under
        // ANY key, so the glued single-token form (`session:eyJ…` — the shape a log
        // line or config paste carries) must scrub identically to the spaced form.
        // Before the fallback, only credential-label keys (`api_key:sk-…`) redacted
        // here and every other key's glued secret rode through opt-in telemetry.
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJhIjoxfQ.SflKxwRJSMeKKF2QT4fwpM";
        // Spaced and glued forms agree on the same value under the same label.
        assert_eq!(
            scrub_pii(&format!("login session: {jwt} expired")),
            "login session: [REDACTED_TOKEN] expired"
        );
        assert_eq!(
            scrub_pii(&format!("login session:{jwt} expired")),
            "login session=[REDACTED_TOKEN] expired"
        );

        // The same fallback covers every value shape `scrub_value_kind` knows.
        assert_eq!(
            scrub_pii("note:sk-proj-abcdefghijklmnop"),
            "note=[REDACTED_KEY]"
        );
        assert_eq!(
            scrub_pii("profile:john.doe@example.com"),
            "profile=[REDACTED_EMAIL]"
        );
        assert_eq!(scrub_pii("ref:123456789012"), "ref=[REDACTED_NUMBER]");

        // Ordinary colon prose, clock times, and short numeric labels stay untouched.
        assert_eq!(
            scrub_pii("note:the meeting starts at noon"),
            "note:the meeting starts at noon"
        );
        assert_eq!(
            scrub_pii("meeting 10:30:45 sharp"),
            "meeting 10:30:45 sharp"
        );
        assert_eq!(scrub_pii("ratio:5.5"), "ratio:5.5");
        assert_eq!(scrub_pii("db:host:5432"), "db:host:5432");
        // URLs keep their existing behavior: the scheme colon is never split.
        assert_eq!(
            scrub_pii("link:https://site.io/docs"),
            "link:https://site.io/docs"
        );
    }

    #[test]
    fn scrub_pii_leading_equals_secret_tokens_under_no_label() {
        // `split_once('=')` matches at index 0, so a leading-`=` token (`=sk-…`,
        // `=eyJ…` — a paste artifact or a spreadsheet formula fragment) scrubs the
        // secret-shaped right-hand side under an empty label. The on-screen
        // classifier splits on `=` and flags these tokens regardless, so this is
        // the contract the TypeScript scrubber mirrors (`eqIdx >= 0`, not `> 0`).
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJhIjoxfQ.SflKxwRJSMeKKF2QT4fwpM";
        assert_eq!(
            scrub_pii("=sk_live_FIXTURE-not-a-real-key"),
            "=[REDACTED_KEY]"
        );
        assert_eq!(scrub_pii(&format!("={jwt}")), "=[REDACTED_TOKEN]");
        assert_eq!(scrub_pii("=john.doe@example.com"), "=[REDACTED_EMAIL]");
        assert_eq!(scrub_pii("=12345678901"), "=[REDACTED_NUMBER]");
        // Benign leading-`=` tokens with no secret shape stay untouched.
        assert_eq!(scrub_pii("= the answer"), "= the answer");
        assert_eq!(scrub_pii("=hunter2"), "=hunter2");
    }

    #[test]
    fn scrub_pii_covers_modern_provider_token_shapes() {
        // Stripe secret/restricted keys, GitHub fine-grained + app tokens, Slack non-bot
        // tokens, and Hugging Face tokens are as live as the classic `sk-`/`ghp_` shapes.
        let leaked = concat!(
            "stripe sk_live_FIXTURE-not-a-real-key and rk_live_Mrk9xQ2bB7, ",
            "PAT github_pat_11ABCDEFG0someLongFineGrainedToken, ",
            "ghs_16C7e42F292c6912E7610c2f294c009a47aeb1c9, ",
            "slack xoxp-user-token-here and xapp-1-A0SBHSD, ",
            "hf_qwRTyuiOPasdfGHjklZXcvbnnm1234567890"
        );
        let scrubbed = scrub_pii(leaked);
        for secret in [
            "sk_live_FIXTURE-not-a-real-key",
            "rk_live_Mrk9xQ2bB7",
            "github_pat_11ABCDEFG0someLongFineGrainedToken",
            "ghs_16C7e42F292c6912E7610c2f294c009a47aeb1c9",
            "xoxp-user-token-here",
            "xapp-1-A0SBHSD",
            "hf_qwRTyuiOPasdfGHjklZXcvbnnm1234567890",
        ] {
            assert!(
                !scrubbed.contains(secret),
                "must scrub {secret}, got: {scrubbed}"
            );
        }
        assert_eq!(scrubbed.matches("[REDACTED_KEY]").count(), 7);
    }

    #[test]
    fn scrub_pii_leaves_ordinary_provider_words_alone() {
        // The extended shapes must not eat ordinary prose: short `hf_`-prefixed identifiers
        // and words that merely resemble a prefix stay intact.
        for safe in [
            "set hf_model_path before training",
            "the xoxo emoji ships with every message",
            "github pages and github actions run ci",
            "published via pk_live lookalike words only",
        ] {
            assert_eq!(scrub_pii(safe), safe, "must not scrub: {safe}");
        }
    }

    #[test]
    fn scrub_pii_hf_floor_is_twenty_characters() {
        // The `hf_` length floor is a parity surface: the spoken-PII detector
        // (`PROVIDER_SECRET_PREFIX_PATTERN` in the web app) and the screen
        // classifier (`has_secret_token`) must count an `hf_` token at exactly
        // this floor — 20+ total, 17+ after the prefix — or one path offers a
        // 19-character identifier like `hf_model_checkpoint` for beeping while
        // the others treat it as an ordinary word. Pin the floor here so the
        // scrubber cannot silently drift from them.
        let below = format!("hf_{}", "a".repeat(16)); // 19 total — one short
        let at_floor = format!("hf_{}", "a".repeat(17)); // 20 total — the floor
        assert_eq!(below.len(), 19);
        assert_eq!(at_floor.len(), 20);
        // Below the floor stays an ordinary identifier, even in prose.
        let below_prose = format!("load {below} early");
        assert_eq!(scrub_pii(&below_prose), below_prose);
        // At the floor a real-length token is scrubbed and marked.
        let scrubbed = scrub_pii(&format!("leaked {at_floor} here"));
        assert!(!scrubbed.contains(&at_floor), "must scrub the at-floor token: {scrubbed}");
        assert!(scrubbed.contains("[REDACTED_KEY]"), "must mark the scrub: {scrubbed}");
    }

    #[test]
    fn scrub_pii_akia_aiza_floor_is_sixteen_characters() {
        // `aiza`/`akia` collide with ordinary words — the surname "Aizawa" above
        // all — so, like `hf_`, they only count as keys at the length floor the
        // on-screen classifier (`has_secret_token`) enforces: 16+ total, 12+ past
        // the prefix (a real AWS access key id is 20 characters, a Google API key
        // 39). The web detector (`PROVIDER_SECRET_PREFIX_PATTERN`) and scrubber
        // (`scrubPiiLocal`) use the same floor, so pin it here too — or the
        // scrubber destroys such a word in the preview and telemetry while every
        // other path leaves it alone.
        let below = format!("aiza{}", "a".repeat(11)); // 15 total — one short
        assert_eq!(below.len(), 15);
        let below_prose = format!("load {below} early");
        assert_eq!(scrub_pii(&below_prose), below_prose);
        let at_floor = format!("akia{}", "a".repeat(12)); // 16 total — the floor
        assert_eq!(at_floor.len(), 16);
        let scrubbed = scrub_pii(&format!("leaked {at_floor} here"));
        assert!(
            !scrubbed.contains(&at_floor),
            "must scrub the at-floor token: {scrubbed}"
        );
        assert!(
            scrubbed.contains("[REDACTED_KEY]"),
            "must mark the scrub: {scrubbed}"
        );
        // Ordinary surnames and brand names stay intact; real key shapes are scrubbed.
        for safe in ["aizawa", "Akia", "director aizawa spoke", "the Akia brand"] {
            assert_eq!(scrub_pii(safe), safe, "must not scrub: {safe}");
        }
        let google_shape = format!("AIza{}", "K".repeat(35)); // 39 — real Google shape
        for leaked in ["AKIAIOSFODNN7EXAMPLE", google_shape.as_str()] {
            let scrubbed = scrub_pii(&format!("leaked {leaked} here"));
            assert!(!scrubbed.contains(leaked), "must scrub {leaked}: {scrubbed}");
            assert!(
                scrubbed.contains("[REDACTED_KEY]"),
                "must mark the scrub: {scrubbed}"
            );
        }
    }

    #[test]
    fn endpoint_normalizes_trailing_slash() {
        let cfg = ApiEndpointConfig::new("http://127.0.0.1:8080/", None);
        assert_eq!(
            cfg.endpoint("/v1/models/manifest"),
            "http://127.0.0.1:8080/v1/models/manifest"
        );
        assert_eq!(
            cfg.resolve_url("https://uploads.example.com/slot/1"),
            "https://uploads.example.com/slot/1"
        );
        assert_eq!(
            cfg.resolve_url("/v1/jobs/123/stream"),
            "http://127.0.0.1:8080/v1/jobs/123/stream"
        );
    }

    #[cfg(feature = "telemetry")]
    #[test]
    fn nda_lock_blocks_telemetry_batch_creation() {
        let diff = EditDiff {
            raw_asr: "cơ sơ test@example.com".into(),
            llm_draft: None,
            user_final: "Cursor test@example.com".into(),
            edit_type: EditType::WordFix,
            audio_clip_ref: Some("should-not-leak".into()),
            created_at_unix: 1_700_000_000,
        };

        let nda_project = sample_project(true);
        assert!(
            build_scrubbed_text_diff_batch(
                true,
                &nda_project,
                "anon-1",
                "0.1.0",
                "whisper-base",
                None,
                std::slice::from_ref(&diff),
            )
            .is_none()
        );

        let open_project = sample_project(false);
        let batch = build_scrubbed_text_diff_batch(
            true,
            &open_project,
            "anon-1",
            "0.1.0",
            "whisper-base",
            None,
            &[diff],
        )
        .expect("opt-in non-NDA batch should build");
        assert_eq!(batch.corrections[0].raw_asr, "cơ sơ [REDACTED_EMAIL]");
        assert_eq!(batch.corrections[0].user_final, "Cursor [REDACTED_EMAIL]");
        assert!(batch.corrections[0].audio_clip_ref.is_none());
    }

    #[cfg(any(feature = "cloud-boost", feature = "telemetry"))]
    async fn read_http_request(
        socket: &mut tokio::net::TcpStream,
    ) -> (String, String, String, Vec<u8>) {
        use tokio::io::AsyncReadExt;

        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            let n = socket.read(&mut tmp).await.unwrap();
            assert!(n > 0, "unexpected EOF while reading HTTP headers");
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };

        let header_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let mut lines = header_str.lines();
        let request_line = lines.next().unwrap_or_default();
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or_default().to_string();
        let path = parts.next().unwrap_or_default().to_string();

        let content_length: usize = lines
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse().ok())
                    .flatten()
            })
            .unwrap_or(0);

        while buf.len() < header_end + content_length {
            let n = socket.read(&mut tmp).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }

        let body = buf[header_end..header_end + content_length].to_vec();
        (method, path, header_str, body)
    }

    /// `GET /v1/jobs/{job_id}` decodes into the typed [`CloudBoostJobStatus`] the cloud emits,
    /// so a client can recover a job it is no longer streaming without re-running it.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn fetch_job_status_decodes_the_point_in_time_snapshot() {
        use tinycut_core_domain::CloudBoostJobState;
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let job_id = Uuid::new_v4();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, headers, _) = read_http_request(&mut sock).await;
            assert_eq!(method, "GET");
            assert_eq!(path, format!("/v1/jobs/{job_id}"));
            assert!(
                headers
                    .to_ascii_lowercase()
                    .contains("authorization: bearer test-token")
            );

            let snapshot = CloudBoostJobStatus {
                job_id,
                task: CloudBoostTaskKind::FixSubtitles,
                status: CloudBoostJobState::Processing,
                stage: "fixing".into(),
                percent: 50,
                message: "llm rewriting".into(),
                error: None,
            };
            let body = serde_json::to_string(&snapshot).unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let backend = CloudBoostBackend::new(&base_url, Some("test-token".into()));
        let status = backend.fetch_job_status(job_id).await.unwrap();
        assert_eq!(status.job_id, job_id);
        assert_eq!(status.task, CloudBoostTaskKind::FixSubtitles);
        assert_eq!(status.status, CloudBoostJobState::Processing);
        assert_eq!(status.stage, "fixing");
        assert_eq!(status.percent, 50);
        assert_eq!(status.error, None);
        assert!(
            !status.status.is_terminal(),
            "a processing job is still running"
        );

        server.await.unwrap();
    }

    /// Serves one canned response to a single `DELETE /v1/jobs/{job_id}`, the same way
    /// [`serve_job_result`] serves the result read. `with_identity` decides whether the backend is
    /// built with an anonymous id, so a test can exercise both the attributed and the
    /// capability-only path against the identical server.
    #[cfg(feature = "cloud-boost")]
    async fn serve_cancel(
        status_line: &str,
        content_type: &str,
        body: &str,
        extra_headers: &str,
        with_identity: bool,
    ) -> (CloudBoostBackend, tokio::task::JoinHandle<()>, Uuid) {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let job_id = Uuid::new_v4();
        let expected_path = format!("/v1/jobs/{job_id}");
        let body = body.replace("__JOB_ID__", &job_id.to_string());
        let status_line = status_line.to_string();
        let content_type = content_type.to_string();
        let extra_headers = extra_headers.to_string();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, headers, _body) = read_http_request(&mut sock).await;
            assert_eq!(
                method, "DELETE",
                "cancelling must not be a read: a `GET` here would leave the job running"
            );
            assert_eq!(path, expected_path);
            assert!(
                headers
                    .to_ascii_lowercase()
                    .contains("authorization: bearer test-token"),
            );
            let identity_present = headers.to_ascii_lowercase().contains(&format!(
                "{}: caller-anon-id",
                ANONYMOUS_CLIENT_ID_HEADER.to_ascii_lowercase()
            ));
            assert_eq!(
                identity_present, with_identity,
                "the identity header must ride the cancel exactly when the backend has one"
            );
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {ct}\r\n{extra}Content-Length: {len}\r\nConnection: close\r\n\r\n{body}",
                status = status_line,
                ct = content_type,
                extra = extra_headers,
                len = body.len(),
                body = body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let backend = CloudBoostBackend::new(&base_url, Some("test-token".into()));
        let backend = if with_identity {
            backend.with_anonymous_client_id("caller-anon-id")
        } else {
            backend
        };
        (backend, server, job_id)
    }

    /// `DELETE /v1/jobs/{job_id}` is sent as a `DELETE` carrying the caller's identity, and the
    /// backend's receipt decodes into [`CloudBoostJobCancellation`] — the client can now assert the
    /// job really stopped instead of trusting a status code.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn cancel_job_sends_a_delete_and_decodes_the_receipt() {
        use tinycut_core_domain::CloudBoostJobState;

        let (backend, server, job_id) = serve_cancel(
            "200 OK",
            "application/json",
            r#"{"job_id":"__JOB_ID__","status":"failed","proxy_purged":true}"#,
            "",
            true,
        )
        .await;

        let receipt = backend
            .cancel_job(job_id)
            .await
            .expect("a cancellable job answers with its receipt")
            .expect("the published receipt must decode");
        assert_eq!(receipt.job_id, job_id);
        assert_eq!(receipt.status, CloudBoostJobState::Failed);
        assert!(receipt.proxy_purged, "the backend reported the proxy purge");
        assert!(
            receipt.is_terminal(),
            "a cancelled job is terminal, which is what lets a UI stop spinning on it"
        );

        server.await.unwrap();
    }

    /// A backend that has not caught up with the purge field still gets a receipt: `proxy_purged`
    /// is optional on the read side, so deploying the client before the server cannot turn a
    /// successful cancel into a client-visible failure.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn cancel_job_tolerates_a_backend_that_cannot_report_the_purge() {
        use tinycut_core_domain::CloudBoostJobState;

        let (backend, server, job_id) = serve_cancel(
            "200 OK",
            "application/json",
            r#"{"job_id":"__JOB_ID__","status":"failed"}"#,
            "",
            false,
        )
        .await;

        let receipt = backend.cancel_job(job_id).await.unwrap().expect("decoded");
        assert_eq!(receipt.status, CloudBoostJobState::Failed);
        assert!(!receipt.proxy_purged);

        server.await.unwrap();
    }

    /// A success the client cannot read is **not** a failure: the cancel already happened, so
    /// reporting an error would invite a retry of a call that succeeded. A bare `204` and an
    /// off-shape body both read as `Ok(None)` — cancelled, details unknown.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn cancel_job_reads_an_unreadable_success_as_cancelled_with_unknown_detail() {
        for (status_line, content_type, body) in [
            ("204 No Content", "application/json", ""),
            ("200 OK", "application/json", "{}"),
            ("200 OK", "application/json", "not json at all"),
            ("200 OK", "application/json", r#"{"status":"failed"}"#),
        ] {
            let (backend, server, job_id) =
                serve_cancel(status_line, content_type, body, "", false).await;
            let receipt = backend.cancel_job(job_id).await;
            assert_eq!(
                receipt.expect("an unreadable success must not fail the call"),
                None,
                "`{status_line}` with body {body:?} must read as cancelled-but-unknown"
            );
            server.await.unwrap();
        }
    }

    /// A `job_id` that belongs to another identity is refused with the backend's own code and
    /// message quoted — the ownership rule on
    /// [`tinycut_core_domain::CloudBoostJobCancellation`], enforced on the wire.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn cancel_job_reports_someone_elses_job_as_a_server_rejection() {
        let (backend, server, job_id) = serve_cancel(
            "400 Bad Request",
            "application/json",
            r#"{"error":{"code":"anonymous_client_id_mismatch","message":"x-tinycut-anonymous-client-id does not match the owner of this Cloud Boost job"}}"#,
            "",
            true,
        )
        .await;

        let err = backend.cancel_job(job_id).await.unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("anonymous_client_id_mismatch"),
            "the refusal must quote the backend's code, got: {message}"
        );

        server.await.unwrap();
    }

    /// A job that already finished is a `conflict`, not a success — the client must be able to tell
    /// "read the result you paid for" from "your cancel worked", and only the code carries that.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn cancel_job_reports_an_already_finished_job_as_a_conflict() {
        let (backend, server, job_id) = serve_cancel(
            "409 Conflict",
            "application/json",
            r#"{"error":{"code":"conflict","message":"cloud boost job __JOB_ID__ already succeeded; nothing to cancel","details":{"status":"succeeded"}}}"#,
            "",
            false,
        )
        .await;

        let err = backend.cancel_job(job_id).await.unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("conflict") && message.contains("already succeeded"),
            "the refusal must quote the server's code and message, got: {message}"
        );

        server.await.unwrap();
    }

    /// A version-drifted backend is refused on the cancel path before its body is read, exactly as
    /// on the handshake, the stream, the status poll and the result read.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn a_foreign_protocol_header_refuses_the_cancel() {
        let (backend, server, job_id) = serve_cancel(
            "200 OK",
            "application/json",
            r#"{"job_id":"__JOB_ID__","status":"failed","proxy_purged":true}"#,
            "x-tinycut-protocol-version: v2\r\n",
            false,
        )
        .await;

        let err = backend.cancel_job(job_id).await.unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("v2") && message.contains(PROTOCOL_VERSION),
            "the mismatch must name both versions, got: {message}"
        );

        server.await.unwrap();
    }

    /// A backend that answers the cancel of one job with a receipt for another is a cross-wired
    /// response, and must be refused rather than recorded as "job B is cancelled".
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn cancel_job_refuses_a_receipt_for_another_job() {
        let (backend, server, job_id) = serve_cancel(
            "200 OK",
            "application/json",
            r#"{"job_id":"00000000-0000-0000-0000-000000000000","status":"failed","proxy_purged":true}"#,
            "",
            false,
        )
        .await;

        let err = backend.cancel_job(job_id).await.unwrap_err();
        assert!(
            err.to_string()
                .contains("00000000-0000-0000-0000-000000000000"),
            "the mismatch must name the job the backend answered for, got: {err}"
        );

        server.await.unwrap();
    }

    /// Every non-streaming JSON read (`/v1/models/manifest`, `/v1/jobs/{id}`, `/v1/jobs/{id}/result`)
    /// is capped, so a runaway or hostile backend fails with an actionable error instead of
    /// growing the client's heap: an over-cap `Content-Length` is refused before the body is
    /// read, and a body that grows past the cap mid-stream aborts the read.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn json_reads_refuse_runaway_bodies() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let job_id = Uuid::new_v4();

        // 1. A job status snapshot announcing an over-cap Content-Length is refused before any
        //    body byte is read.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let job_server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                MAX_JOB_STATUS_BYTES as u64 + 1
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });
        let backend = CloudBoostBackend::new(format!("http://{addr}"), None);
        let err = backend.fetch_job_status(job_id).await.unwrap_err();
        assert!(
            err.to_string().contains("byte cap"),
            "expected an over-cap status refusal, got: {err}"
        );
        job_server.await.unwrap();

        // 2. A stored job result that grows past the SSE frame cap mid-stream (no
        //    Content-Length) aborts the recovery read instead of buffering the whole body.
        let limits = SseStreamLimits {
            max_frame_bytes: 4096,
            ..SseStreamLimits::default()
        };
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let result_server = tokio::spawn(async move {
            let (mut sock, _) = listener2.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await;
            let header =
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n";
            let _ = sock.write_all(header.as_bytes()).await;
            let chunk = vec![b' '; 1024];
            let mut written = 0usize;
            while written <= 64 * 1024 {
                if sock.write_all(&chunk).await.is_err() {
                    break;
                }
                written += chunk.len();
            }
        });
        let backend2 =
            CloudBoostBackend::new(format!("http://{addr2}"), None).with_sse_limits(limits);
        let err = backend2
            .fetch_job_result::<Transcript>(job_id)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("byte cap"),
            "expected a mid-stream result refusal, got: {err}"
        );
        result_server.await.unwrap();

        // 3. The OTA manifest read carries the same bound.
        let listener3 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr3 = listener3.local_addr().unwrap();
        let manifest_server = tokio::spawn(async move {
            let (mut sock, _) = listener3.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                MAX_MANIFEST_BYTES as u64 + 1
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });
        let backend3 = CloudBoostBackend::new(format!("http://{addr3}"), None);
        let err = backend3.fetch_model_manifest().await.unwrap_err();
        assert!(
            err.to_string().contains("byte cap"),
            "expected an over-cap manifest refusal, got: {err}"
        );
        manifest_server.await.unwrap();
    }

    /// The OTA manifest fetch enforces the same artifact-safety rule as the model-hub
    /// downloader — one published rule from `tinycut-core-domain`, applied at every door — so a
    /// backend (or a spoofed proxy) cannot hand this client a manifest pointing at a
    /// non-HTTPS/non-loopback URL, or carrying a malformed digest, and have any of it reach the
    /// downloader.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn fetch_model_manifest_refuses_unsafe_artifacts_the_downloader_would_reject() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        // Serves one canned manifest body once, returning the backend that reads it and the
        // server task to await.
        let serve_manifest = |body: String| async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let _ = read_http_request(&mut sock).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
            (
                CloudBoostBackend::new(format!("http://{addr}"), None),
                server,
            )
        };

        // 1. A non-loopback HTTP download URL is refused at the door, quoting the rule.
        let (backend, server) = serve_manifest(
            r#"{"generated_at_unix":1,"models":[{"model_type":"asr","tier":"mobile","version":"1.0.0","download_url":"http://evil.test/m.bin","sha256":"","size_bytes":1}]}"#
                .to_string(),
        )
        .await;
        let err = backend.fetch_model_manifest().await.unwrap_err();
        // The refusal names the published field *and* the rule that broke, so the message points at
        // a fixable URL rather than at "this URL is bad" — the same words a backend refusing a
        // candidate release uses, because both come from one published predicate.
        let text = err.to_string();
        assert!(
            text.contains(tinycut_core_domain::MODEL_FIELD_DOWNLOAD_URL),
            "expected the artifact-safety refusal to name the field, got: {err}"
        );
        assert!(
            text.contains(
                tinycut_core_domain::ModelArtifactUrlViolation::InsecureHttpHost.description()
            ),
            "expected the artifact-safety refusal to name the rule, got: {err}"
        );
        server.await.unwrap();

        // 2. A malformed digest is refused just as loudly: it could never match a real file,
        //    and accepting it would silently switch digest verification off for that model.
        let (backend, server) = serve_manifest(
            r#"{"generated_at_unix":1,"models":[{"model_type":"asr","tier":"mobile","version":"1.0.0","download_url":"https://cdn.tinycut.test/m.bin","sha256":"DEADBEEF","size_bytes":1}]}"#
                .to_string(),
        )
        .await;
        let err = backend.fetch_model_manifest().await.unwrap_err();
        assert!(
            err.to_string().contains("invalid sha256"),
            "expected the digest-format refusal, got: {err}"
        );
        server.await.unwrap();

        // 3. A well-formed manifest — HTTPS artifact, 64-hex digest — still passes, so the new
        //    gate refuses only what the downloader itself would have refused.
        let (backend, server) = serve_manifest(
            r#"{"generated_at_unix":1,"models":[{"model_type":"asr","tier":"mobile","version":"1.0.0","download_url":"https://cdn.tinycut.test/m.bin","sha256":"ab71830b10d8c793e21e716ff2e1dcd0fb47af0f7b16305b3b17197fe15e55bc","size_bytes":1}]}"#
                .to_string(),
        )
        .await;
        let manifest = backend.fetch_model_manifest().await.unwrap();
        assert_eq!(manifest.models.len(), 1);
        server.await.unwrap();
    }

    /// Serves one canned HTTP response for `GET /v1/jobs/{job_id}/result`, substituting every
    /// `__JOB_ID__` placeholder in the body with the id it is asked for. Returns the backend that
    /// reads it, the server task, and that id, so a test can build a body before the id exists.
    #[cfg(feature = "cloud-boost")]
    async fn serve_job_result(
        status_line: &str,
        content_type: &str,
        body: &str,
        extra_headers: &str,
    ) -> (CloudBoostBackend, tokio::task::JoinHandle<()>, Uuid) {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let job_id = Uuid::new_v4();
        let expected_path = format!("/v1/jobs/{job_id}/result");
        let body = body.replace("__JOB_ID__", &job_id.to_string());
        let status_line = status_line.to_string();
        let content_type = content_type.to_string();
        let extra_headers = extra_headers.to_string();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, headers, _body) = read_http_request(&mut sock).await;
            assert_eq!(method, "GET");
            assert_eq!(path, expected_path);
            assert!(
                headers
                    .to_ascii_lowercase()
                    .contains("authorization: bearer test-token")
            );
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {ct}\r\n{extra}Content-Length: {len}\r\nConnection: close\r\n\r\n{body}",
                status = status_line,
                ct = content_type,
                extra = extra_headers,
                len = body.len(),
                body = body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        (
            CloudBoostBackend::new(&base_url, Some("test-token".into())),
            server,
            job_id,
        )
    }

    /// `GET /v1/jobs/{job_id}/result` hands back the stored payload of a finished job, so a client
    /// that lost the SSE `result` frame recovers the transcript instead of re-running the job and
    /// paying for the GPU work a second time.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn fetch_job_result_recovers_a_finished_jobs_payload() {
        use tinycut_core_domain::TranscriptSegment;

        let transcript = Transcript {
            locale: "vi-VN".into(),
            asr_model_version: "whisper-base-q5_1".into(),
            llm_model_version: None,
            segments: vec![TranscriptSegment {
                id: Uuid::new_v4(),
                start_ms: 1200,
                end_ms: 3400,
                raw_asr: "xin chào".into(),
                llm_draft: None,
                text: "Xin chào".into(),
                speaker: Some("S1".into()),
                words: vec![],
            }],
        };
        let body = serde_json::to_string(&serde_json::json!({
            "job_id": "__JOB_ID__",
            "task": "transcribe",
            "result": serde_json::to_value(&transcript).unwrap(),
        }))
        .unwrap();

        let (backend, server, job_id) =
            serve_job_result("200 OK", "application/json", &body, "").await;

        let recovered: Transcript = backend.fetch_job_result(job_id).await.unwrap();
        assert_eq!(recovered.locale, "vi-VN");
        assert_eq!(recovered.segments.len(), 1);
        assert_eq!(recovered.segments[0].text, "Xin chào");

        server.await.unwrap();
    }

    /// A job that has not succeeded yet has no payload, and the `conflict` refusal reads as the
    /// usual [`ServerRejection`] — the server's own code and message quoted, not an opaque status.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn fetch_job_result_reports_a_not_finished_job_as_a_server_rejection() {
        let body = r#"{"error":{"code":"conflict","message":"job __JOB_ID__ has not succeeded yet","details":{"status":"processing"}}}"#;
        let (backend, server, job_id) =
            serve_job_result("409 Conflict", "application/json", body, "").await;

        let err = backend
            .fetch_job_result::<Transcript>(job_id)
            .await
            .unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("conflict") && message.contains("has not succeeded yet"),
            "the refusal must quote the server's code and message, got: {message}"
        );

        server.await.unwrap();
    }

    /// A version-drifted backend is refused on the result path before its body is parsed, exactly
    /// as on the handshake, the stream and the status poll.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn a_foreign_protocol_header_refuses_the_job_result_read() {
        let body = r#"{"job_id":"__JOB_ID__","task":"transcribe","result":{}}"#;
        let (backend, server, job_id) = serve_job_result(
            "200 OK",
            "application/json",
            body,
            "x-tinycut-protocol-version: v2\r\n",
        )
        .await;

        let err = backend
            .fetch_job_result::<Transcript>(job_id)
            .await
            .unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("v2") && message.contains(PROTOCOL_VERSION),
            "the mismatch must name both versions, got: {message}"
        );

        server.await.unwrap();
    }

    /// A payload that is not the shape the job's task publishes is refused loudly rather than
    /// decoded into a plausible-but-empty result — an empty transcript out of a recovered job is
    /// precisely the silent failure this endpoint exists to remove.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn fetch_job_result_refuses_a_payload_that_does_not_match_its_task() {
        let track_list =
            r#"[{"track_id":1,"kind":"face","enabled":true,"whitelisted":false,"keyframes":[]}]"#;
        let body =
            format!(r#"{{"job_id":"__JOB_ID__","task":"detect_privacy","result":{track_list}}}"#);

        // Asking for a Transcript out of a detect_privacy job must fail, and name the task.
        let (backend, server, job_id) =
            serve_job_result("200 OK", "application/json", &body, "").await;
        let err = backend
            .fetch_job_result::<Transcript>(job_id)
            .await
            .unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("detect_privacy"),
            "the error must name the task, got: {message}"
        );
        server.await.unwrap();

        // The same payload read as its published shape succeeds, so the refusal is about the task
        // the backend reported, not about the JSON being unreadable.
        let (backend2, server2, job_id2) =
            serve_job_result("200 OK", "application/json", &body, "").await;
        let tracks: Vec<RedactionTrack> = backend2.fetch_job_result(job_id2).await.unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].kind, tinycut_core_domain::RedactionKind::Face);
        server2.await.unwrap();
    }

    /// An envelope whose `job_id` is not the one asked for is refused: a caching proxy or a
    /// cross-wired backend answering with somebody else's payload must never land in a timeline.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn fetch_job_result_refuses_an_envelope_for_another_job() {
        let body = r#"{"job_id":"00000000-0000-0000-0000-000000000000","task":"transcribe","result":{"locale":"en-US","asr_model_version":"whisper-base-q5_1","llm_model_version":null,"segments":[]}}"#;
        let (backend, server, job_id) =
            serve_job_result("200 OK", "application/json", body, "").await;

        let err = backend
            .fetch_job_result::<Transcript>(job_id)
            .await
            .unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("00000000-0000-0000-0000-000000000000"),
            "the error must name the job it actually got, got: {message}"
        );

        server.await.unwrap();
    }

    /// `GET /v1/version` decodes into the typed [`ServerVersionInfo`] the cloud emits, and the
    /// convenience gate reports compatibility against the version this client implements.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn the_version_probe_reports_the_backend_protocol_version() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _headers, _body) = read_http_request(&mut sock).await;
            assert_eq!(method, "GET");
            assert_eq!(path, "/v1/version");

            let body = serde_json::to_string(&ServerVersionInfo::new("v1")).unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let backend = CloudBoostBackend::new(&base_url, None);
        let info = backend.server_version().await.unwrap();
        assert_eq!(info.protocol_version, "v1");
        assert!(info.supports(PROTOCOL_VERSION));
        assert!(
            !info.supports("v2"),
            "a v2 backend is not the /v1 contract this client implements"
        );

        server.await.unwrap();
    }

    /// A backend that speaks a different version is reported incompatible, not trusted merely for
    /// answering — the whole reason the probe exists.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn a_version_mismatch_is_reported_incompatible() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (_method, _path, _headers, _body) = read_http_request(&mut sock).await;
            let body = serde_json::to_string(&ServerVersionInfo::new("v2")).unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let backend = CloudBoostBackend::new(&base_url, None);
        assert!(
            !backend.is_protocol_compatible().await.unwrap(),
            "a v2 backend must not read as compatible to a v1 client merely for answering"
        );

        server.await.unwrap();
    }

    /// The response-header gate reads exactly the announced version: absent, empty, padded, or
    /// exact-`v1` headers stay compatible; any other explicit version refuses the backend.
    #[cfg(feature = "cloud-boost")]
    #[test]
    fn the_protocol_header_gate_only_refuses_an_explicit_foreign_version() {
        use reqwest::header::{HeaderMap, HeaderValue};

        let mut headers = HeaderMap::new();
        assert_eq!(
            protocol_version_mismatch(&headers),
            None,
            "a peer that never stamps the header stays compatible"
        );

        headers.insert(PROTOCOL_VERSION_HEADER, HeaderValue::from_static("v1"));
        assert_eq!(protocol_version_mismatch(&headers), None);

        headers.insert(PROTOCOL_VERSION_HEADER, HeaderValue::from_static("  v1  "));
        assert_eq!(
            protocol_version_mismatch(&headers),
            None,
            "surrounding whitespace is not a different version"
        );

        headers.insert(PROTOCOL_VERSION_HEADER, HeaderValue::from_static(""));
        assert_eq!(
            protocol_version_mismatch(&headers),
            None,
            "an empty header is unknown, not foreign"
        );

        headers.insert(PROTOCOL_VERSION_HEADER, HeaderValue::from_static("v2"));
        assert_eq!(protocol_version_mismatch(&headers).as_deref(), Some("v2"));

        headers.insert(PROTOCOL_VERSION_HEADER, HeaderValue::from_static("v0"));
        assert_eq!(
            protocol_version_mismatch(&headers).as_deref(),
            Some("v0"),
            "an older tag is as incompatible as a newer one"
        );
    }

    /// A backend that stamps a different `/v1` version on the create response is refused before
    /// its body is parsed — one clear protocol error instead of a confusing DTO decode failure —
    /// and the mismatch is never retried or uploaded against.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn a_foreign_protocol_header_refuses_the_cloud_boost_handshake() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _headers, _body) = read_http_request(&mut sock).await;
            assert_eq!(method, "POST");
            assert_eq!(path, "/v1/jobs/cloud-boost");

            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{PROTOCOL_VERSION_HEADER}: v2\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let backend = CloudBoostBackend::new(&base_url, None);
        let err = backend
            .run_job_with_progress::<serde_json::Value, _>(
                &sample_create_job_request(),
                b"proxy".to_vec(),
                |_| {},
            )
            .await
            .unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("v2") && message.contains(PROTOCOL_VERSION),
            "the refusal must quote both versions: {message}"
        );

        server.await.unwrap();
    }

    /// The recovery poll is gated too: `GET /v1/jobs/{job_id}` is the call a client makes exactly
    /// when it is reading a job it did not start, so a version-drifted backend must answer with one
    /// clear protocol refusal instead of a `CloudBoostJobStatus` decode failure — which the
    /// reconnect loop would otherwise report as a transient stream drop and retry forever.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn a_foreign_protocol_header_refuses_the_job_status_recovery_poll() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let job_id = Uuid::new_v4();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _headers, _body) = read_http_request(&mut sock).await;
            assert_eq!(method, "GET");
            assert_eq!(path, format!("/v1/jobs/{job_id}"));

            // A `v2` snapshot: well-formed JSON of a shape this client was never written for.
            let body = r#"{"phase":"running"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{PROTOCOL_VERSION_HEADER}: v2\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let backend = CloudBoostBackend::new(&base_url, None);
        let err = backend.fetch_job_status(job_id).await.unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("v2") && message.contains(PROTOCOL_VERSION),
            "the refusal must quote both versions: {message}"
        );
        assert!(
            message.contains(&job_id.to_string()),
            "the refusal must name the job it refused to read: {message}"
        );
        assert!(
            !message.contains("invalid job status JSON"),
            "a protocol refusal must not surface as a DTO decode failure: {message}"
        );

        server.await.unwrap();
    }

    /// A backend stamping the *compatible* version on the recovery poll rides through — the gate
    /// refuses an explicit foreign version only, never the `v1` echo the official control plane
    /// stamps on every ordinary response.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn a_matching_protocol_header_rides_through_the_job_status_recovery_poll() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let job_id = Uuid::new_v4();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _headers, _body) = read_http_request(&mut sock).await;
            assert_eq!(method, "GET");
            assert_eq!(path, format!("/v1/jobs/{job_id}"));

            let snapshot = CloudBoostJobStatus {
                job_id,
                task: CloudBoostTaskKind::Transcribe,
                status: CloudBoostJobState::Succeeded,
                stage: "done".into(),
                percent: 100,
                message: "complete".into(),
                error: None,
            };
            let body = serde_json::to_string(&snapshot).unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{PROTOCOL_VERSION_HEADER}: v1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let status = CloudBoostBackend::new(&base_url, None)
            .fetch_job_status(job_id)
            .await
            .expect("a v1 echo must not trip the recovery gate");
        assert_eq!(status.status, CloudBoostJobState::Succeeded);
        assert_eq!(status.percent, 100);

        server.await.unwrap();
    }

    /// A backend that stamps the *compatible* version on every response rides through the whole
    /// handshake untouched — the gate refuses only explicit mismatches, never a v1 echo.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn a_matching_protocol_header_rides_through_the_full_handshake() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let job_id = Uuid::new_v4();

        let server = tokio::spawn(async move {
            // POST /v1/jobs/cloud-boost — answered with the protocol header stamped in.
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _headers, _body) = read_http_request(&mut sock).await;
            assert_eq!(method, "POST");
            assert_eq!(path, "/v1/jobs/cloud-boost");
            let resp_dto = CreateCloudBoostJobResponse {
                job_id,
                upload_url: format!("/uploads/{job_id}"),
                upload_expires_in_secs: 300,
                stream_path: format!("/v1/jobs/{job_id}/stream"),
            };
            let resp_body = serde_json::to_string(&resp_dto).unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{PROTOCOL_VERSION_HEADER}: v1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                resp_body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();

            // PUT /uploads/{job_id}
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _headers, _body) = read_http_request(&mut sock).await;
            assert_eq!(method, "PUT");
            assert_eq!(path, format!("/uploads/{job_id}"));
            let resp = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            sock.write_all(resp.as_bytes()).await.unwrap();

            // GET /v1/jobs/{job_id}/stream — also stamped with the compatible version.
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _headers, _body) = read_http_request(&mut sock).await;
            assert_eq!(method, "GET");
            assert_eq!(path, format!("/v1/jobs/{job_id}/stream"));
            let sse_body = "event: result\ndata: {}\n\n";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n{PROTOCOL_VERSION_HEADER}: v1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse_body}",
                sse_body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let out: serde_json::Value = CloudBoostBackend::new(&base_url, None)
            .run_job_with_progress(&sample_create_job_request(), b"proxy".to_vec(), |_| {})
            .await
            .unwrap();
        assert_eq!(out, serde_json::json!({}));

        server.await.unwrap();
    }

    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn cloud_boost_executes_v1_post_put_sse_protocol_end_to_end() {
        use tinycut_core_domain::{TranscriptSegment, default_model_manifest};
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let job_id = Uuid::new_v4();

        let expected_transcript = Transcript {
            locale: "vi-VN".into(),
            asr_model_version: "whisper-v3-turbo".into(),
            llm_model_version: Some("qwen2.5-7b-cloud".into()),
            segments: vec![TranscriptSegment {
                id: Uuid::new_v4(),
                start_ms: 0,
                end_ms: 2_000,
                raw_asr: "review cơ sơ".into(),
                llm_draft: Some("Review Cursor.".into()),
                text: "Review Cursor.".into(),
                speaker: Some("Host".into()),
                words: vec![],
            }],
        };
        let expected_for_server = expected_transcript.clone();

        let server = tokio::spawn(async move {
            // 1. GET /health
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, headers, _) = read_http_request(&mut sock).await;
                assert_eq!(method, "GET");
                assert_eq!(path, "/health");
                assert!(
                    headers
                        .to_ascii_lowercase()
                        .contains("authorization: bearer test-token")
                );
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                sock.write_all(resp.as_bytes()).await.unwrap();
            }

            // 2. GET /v1/models/manifest
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, _, _) = read_http_request(&mut sock).await;
                assert_eq!(method, "GET");
                assert_eq!(path, "/v1/models/manifest");
                let body = serde_json::to_string(&default_model_manifest(1_700_000_000)).unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }

            // 3. POST /v1/jobs/cloud-boost
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, _, body) = read_http_request(&mut sock).await;
                assert_eq!(method, "POST");
                assert_eq!(path, "/v1/jobs/cloud-boost");
                let req: CreateCloudBoostJobRequest = serde_json::from_slice(&body).unwrap();
                assert_eq!(req.task, CloudBoostTaskKind::FixSubtitles);
                assert_eq!(req.glossary_terms, vec!["Cursor"]);

                let resp_dto = CreateCloudBoostJobResponse {
                    job_id,
                    upload_url: format!("/uploads/{job_id}"),
                    upload_expires_in_secs: 300,
                    stream_path: format!("/v1/jobs/{job_id}/stream"),
                };
                let resp_body = serde_json::to_string(&resp_dto).unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }

            // 4. PUT /uploads/{job_id}
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, _, body) = read_http_request(&mut sock).await;
                assert_eq!(method, "PUT");
                assert_eq!(path, format!("/uploads/{job_id}"));
                let uploaded: Transcript = serde_json::from_slice(&body).unwrap();
                assert_eq!(uploaded.segments.len(), 1);
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                sock.write_all(resp.as_bytes()).await.unwrap();
            }

            // 5. GET /v1/jobs/{job_id}/stream (SSE)
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, _, _) = read_http_request(&mut sock).await;
                assert_eq!(method, "GET");
                assert_eq!(path, format!("/v1/jobs/{job_id}/stream"));

                let p1 = serde_json::to_string(&JobProgressEvent {
                    job_id,
                    stage: "llm".into(),
                    percent: 50,
                    message: "Polishing bilingual subtitles".into(),
                })
                .unwrap();
                let res_json = serde_json::to_string(&expected_for_server).unwrap();
                let sse_body =
                    format!("event: progress\ndata: {p1}\n\nevent: result\ndata: {res_json}\n\n");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse_body.len(),
                    sse_body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let backend = CloudBoostBackend::new(&base_url, Some("test-token".into()));
        assert!(backend.health_check().await.unwrap());

        let manifest = backend.fetch_model_manifest().await.unwrap();
        assert!(!manifest.models.is_empty());

        let raw = Transcript {
            locale: "vi-VN".into(),
            asr_model_version: "whisper-base-q5_1".into(),
            llm_model_version: None,
            segments: vec![TranscriptSegment {
                id: expected_transcript.segments[0].id,
                start_ms: 0,
                end_ms: 2_000,
                raw_asr: "review cơ sơ".into(),
                llm_draft: None,
                text: "review cơ sơ".into(),
                speaker: Some("Host".into()),
                words: vec![],
            }],
        };

        let mut progress_events = Vec::new();
        let fixed = backend
            .fix_subtitles_with_progress(&raw, &["Cursor".into()], |ev| {
                progress_events.push(ev);
            })
            .await
            .unwrap();

        assert_eq!(progress_events.len(), 1);
        assert_eq!(progress_events[0].percent, 50);
        assert_eq!(fixed, expected_transcript);

        // NDA project must be blocked locally before touching the network.
        let nda_proj = sample_project(true);
        let nda_err = backend
            .transcribe_for_project(&nda_proj, &[], |_| {})
            .await
            .unwrap_err();
        assert!(matches!(nda_err, DomainError::NdaPrivacyBlocked));

        server.await.unwrap();
    }

    /// The control plane attributes a Cloud Boost job to the caller's anonymous identity when
    /// `POST /v1/jobs/cloud-boost` carries [`ANONYMOUS_CLIENT_ID_HEADER`], which is what lets
    /// `DELETE /v1/telemetry/me` cancel and fail this identity's in-flight work on erasure.
    /// The header rides the create call only — the presigned proxy PUT and the SSE stream stay
    /// capability-based — and a backend without an identity keeps sending no header at all.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn the_anonymous_identity_header_rides_the_create_job_post() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        // Two full create → PUT → stream flows on one listener: first without an identity (the
        // historical capability-only call), then with one. The server asserts the header per flow.
        let server = tokio::spawn(async move {
            for expect_identity in [None, Some("anon-77".to_string())] {
                let job_id = Uuid::new_v4();

                // POST /v1/jobs/cloud-boost
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, headers, body) = read_http_request(&mut sock).await;
                assert_eq!(method, "POST");
                assert_eq!(path, "/v1/jobs/cloud-boost");
                let req: CreateCloudBoostJobRequest = serde_json::from_slice(&body).unwrap();
                assert_eq!(req.task, CloudBoostTaskKind::Transcribe);
                let sent_identity = headers
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .find(|(name, _)| name.trim().eq_ignore_ascii_case(ANONYMOUS_CLIENT_ID_HEADER))
                    .map(|(_, value)| value.trim().to_string());
                assert_eq!(
                    sent_identity.as_deref(),
                    expect_identity.as_deref(),
                    "identity header on the create POST"
                );
                let resp_dto = CreateCloudBoostJobResponse {
                    job_id,
                    upload_url: format!("/uploads/{job_id}"),
                    upload_expires_in_secs: 300,
                    stream_path: format!("/v1/jobs/{job_id}/stream"),
                };
                let resp_body = serde_json::to_string(&resp_dto).unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();

                // PUT /uploads/{job_id}: the presigned slot is the capability, no identity header.
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, headers, _) = read_http_request(&mut sock).await;
                assert_eq!(method, "PUT");
                assert_eq!(path, format!("/uploads/{job_id}"));
                assert!(
                    !headers
                        .to_ascii_lowercase()
                        .contains("x-tinycut-anonymous-client-id"),
                    "the presigned PUT must not carry the identity header"
                );
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                sock.write_all(resp.as_bytes()).await.unwrap();

                // GET /v1/jobs/{job_id}/stream: result only, no identity header.
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, headers, _) = read_http_request(&mut sock).await;
                assert_eq!(method, "GET");
                assert_eq!(path, format!("/v1/jobs/{job_id}/stream"));
                assert!(
                    !headers
                        .to_ascii_lowercase()
                        .contains("x-tinycut-anonymous-client-id"),
                    "the SSE stream must not carry the identity header"
                );
                let sse_body = "event: result\ndata: {}\n\n";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse_body.len(),
                    sse_body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let req = sample_create_job_request();

        // Flow 1: no identity configured — the historical capability-only call sends no header.
        let plain: serde_json::Value = CloudBoostBackend::new(&base_url, None)
            .run_job_with_progress(&req, b"proxy".to_vec(), |_| {})
            .await
            .unwrap();
        assert_eq!(plain, serde_json::json!({}));

        // Flow 2: identity configured — the header rides the create POST and the job completes.
        let identified =
            CloudBoostBackend::new(&base_url, None).with_anonymous_client_id("anon-77");
        assert_eq!(identified.anonymous_client_id(), Some("anon-77"));
        let identified_out: serde_json::Value = identified
            .run_job_with_progress(&req, b"proxy".to_vec(), |_| {})
            .await
            .unwrap();
        assert_eq!(identified_out, serde_json::json!({}));

        server.await.unwrap();
    }

    #[cfg(feature = "telemetry")]
    #[tokio::test]
    async fn telemetry_client_enforces_crop_bounds_and_erasure() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let server = tokio::spawn(async move {
            // 1. POST /v1/telemetry/text-diffs
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, _, body) = read_http_request(&mut sock).await;
                assert_eq!(method, "POST");
                assert_eq!(path, "/v1/telemetry/text-diffs");
                let batch: TextDiffTelemetryBatch = serde_json::from_slice(&body).unwrap();
                assert_eq!(batch.corrections[0].user_final, "Cursor [REDACTED_EMAIL]");
                sock.write_all(
                    b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            }
            // 2. DELETE /v1/telemetry/me
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, headers, _) = read_http_request(&mut sock).await;
                assert_eq!(method, "DELETE");
                assert_eq!(path, "/v1/telemetry/me");
                assert!(
                    headers
                        .to_ascii_lowercase()
                        .contains("x-tinycut-anonymous-client-id: anon-42")
                );
                sock.write_all(
                    b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            }
        });

        let client = TelemetryClient::new(ApiEndpointConfig::new(&base_url, None));
        let open_proj = sample_project(false);
        let diff = EditDiff {
            raw_asr: "cơ sơ test@example.com".into(),
            llm_draft: None,
            user_final: "Cursor test@example.com".into(),
            edit_type: EditType::WordFix,
            audio_clip_ref: None,
            created_at_unix: 1_700_000_000,
        };
        let batch = build_scrubbed_text_diff_batch(
            true,
            &open_proj,
            "anon-42",
            "0.1.0",
            "whisper-base-q5_1",
            None,
            &[diff],
        )
        .unwrap();

        client.submit_text_diff_batch(&batch).await.unwrap();
        client.erase_my_telemetry("anon-42").await.unwrap();

        // Oversized hard-negative crop (> 256px) must be rejected locally.
        let oversized = VisionHardNegativeRequest {
            anonymous_client_id: "anon-42".into(),
            app_version: "0.1.0".into(),
            model_version: "rtdetrv2".into(),
            rejected_label: "license_plate".into(),
            crop_width: 512,
            crop_height: 128,
        };
        let err = client
            .upload_vision_hard_negative(true, &open_proj, &oversized, &[0u8; 8], "image/jpeg")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("256x256px"));

        server.await.unwrap();
    }

    /// The hard-negative upload path reads the `201 Created` slot into the published
    /// [`VisionHardNegativeUploadResponse`] and then fills the presigned URL it hands back, so the
    /// slot's three keys, the UUID-string `upload_id`, and the absolute `upload_url` are pinned
    /// end to end here against a stub that answers exactly what `tinycut-cloud` renders. A renamed
    /// key, a non-string `upload_id`, or a relative `upload_url` the client would refuse fails this
    /// test instead of silently bricking the opt-in upload against a real backend — the client-side
    /// half of the same wire shape `tinycut-core-domain`'s typed round trip pins.
    #[cfg(feature = "telemetry")]
    #[tokio::test]
    async fn hard_negative_upload_reads_the_published_slot_and_fills_the_url() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let upload_id = "9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e";
        let upload_path = format!("/crops/{upload_id}");
        // The absolute loopback slot URL a control plane presigns: `is_safe_transport_url` accepts
        // `http://` to 127.0.0.1 and `resolve_url` passes an absolute URL through untouched, so the
        // client PUTs the crop to exactly this URL.
        let upload_url = format!("http://{addr}{upload_path}");
        let slot_body = format!(
            r#"{{"upload_id":"{upload_id}","upload_url":"{upload_url}","expires_in_secs":300}}"#
        );

        let server = tokio::spawn(async move {
            // 1. POST /v1/telemetry/vision-negatives -> the published 201 slot.
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _, body) = read_http_request(&mut sock).await;
            assert_eq!(method, "POST");
            assert_eq!(path, "/v1/telemetry/vision-negatives");
            let req: VisionHardNegativeRequest = serde_json::from_slice(&body).unwrap();
            assert_eq!(req.crop_width, 64);
            assert_eq!(req.crop_height, 64);
            let response = format!(
                "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{slot_body}",
                slot_body.len()
            );
            sock.write_all(response.as_bytes()).await.unwrap();

            // 2. PUT the crop to the presigned URL the slot handed back.
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, headers, body) = read_http_request(&mut sock).await;
            assert_eq!(method, "PUT");
            assert_eq!(path, upload_path);
            assert!(
                headers.to_ascii_lowercase().contains("content-type: image/jpeg"),
                "the crop PUT must carry the caller's content-type, got: {headers}"
            );
            assert_eq!(
                body,
                vec![1u8, 2, 3, 4],
                "the crop bytes must ride the PUT body verbatim"
            );
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        });

        let client = TelemetryClient::new(ApiEndpointConfig::new(&base_url, None));
        let open_proj = sample_project(false);
        let req = VisionHardNegativeRequest {
            anonymous_client_id: "anon-42".into(),
            app_version: "0.1.0".into(),
            model_version: "rtdetrv2-r18-plate".into(),
            rejected_label: "license_plate".into(),
            crop_width: 64,
            crop_height: 64,
        };
        let slot: VisionHardNegativeUploadResponse = client
            .upload_vision_hard_negative(true, &open_proj, &req, &[1, 2, 3, 4], "image/jpeg")
            .await
            .expect("the slot + PUT handshake must succeed");

        // The client hands back exactly the slot the backend published: the UUID-string id, the
        // absolute URL it then filled, and the numeric lifetime all survive the parse intact.
        assert_eq!(slot.upload_id.to_string(), upload_id);
        assert_eq!(slot.upload_url, upload_url);
        assert_eq!(slot.expires_in_secs, 300);

        server.await.unwrap();
    }

    /// A transient connection drop or an object-store 5xx must not silently lose a
    /// user-confirmed false-positive report: the slot POST and the presigned PUT ride the same
    /// bounded retry budget as the Cloud Boost handshake — repeated only when the server invites
    /// it (a 5xx that never spoke `/v1`) or when no HTTP answer ever arrived. The PUT retry does
    /// not re-POST the slot: the overwrite simply takes the same bytes to the same presigned URL.
    #[cfg(feature = "telemetry")]
    #[tokio::test]
    async fn hard_negative_upload_retries_transport_blips_and_store_errors() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let upload_id = "9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e";
        let upload_path = format!("/crops/{upload_id}");
        let upload_url = format!("http://{addr}{upload_path}");
        let slot_body = format!(
            r#"{{"upload_id":"{upload_id}","upload_url":"{upload_url}","expires_in_secs":300}}"#
        );

        let post_count = Arc::new(AtomicUsize::new(0));
        let put_count = Arc::new(AtomicUsize::new(0));
        let server_post = Arc::clone(&post_count);
        let server_put = Arc::clone(&put_count);

        let server = tokio::spawn(async move {
            // POST #1: the request is fully received, then the connection drops before any
            // answer — a transport blip, not a server decision.
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, _, _) = read_http_request(&mut sock).await;
                assert_eq!(method, "POST");
                assert_eq!(path, "/v1/telemetry/vision-negatives");
                server_post.fetch_add(1, Ordering::SeqCst);
                drop(sock);
            }
            // POST #2: the repeat is answered with the published slot.
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, _, _) = read_http_request(&mut sock).await;
                assert_eq!(method, "POST");
                assert_eq!(path, "/v1/telemetry/vision-negatives");
                server_post.fetch_add(1, Ordering::SeqCst);
                let response = format!(
                    "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{slot_body}",
                    slot_body.len()
                );
                sock.write_all(response.as_bytes()).await.unwrap();
            }
            // PUT #1: the object store answers a 5xx without a `/v1` envelope — the peer's
            // fault, worth one repeat.
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, _, body) = read_http_request(&mut sock).await;
                assert_eq!(method, "PUT");
                assert_eq!(path, upload_path);
                assert_eq!(body, vec![1u8, 2, 3, 4]);
                server_put.fetch_add(1, Ordering::SeqCst);
                sock.write_all(
                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            }
            // PUT #2: the idempotent overwrite lands the crop.
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, _, body) = read_http_request(&mut sock).await;
                assert_eq!(method, "PUT");
                assert_eq!(path, upload_path);
                assert_eq!(body, vec![1u8, 2, 3, 4]);
                server_put.fetch_add(1, Ordering::SeqCst);
                sock.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            }
        });

        let client = TelemetryClient::new(ApiEndpointConfig::new(&base_url, None));
        let open_proj = sample_project(false);
        let req = VisionHardNegativeRequest {
            anonymous_client_id: "anon-42".into(),
            app_version: "0.1.0".into(),
            model_version: "rtdetrv2-r18-plate".into(),
            rejected_label: "license_plate".into(),
            crop_width: 64,
            crop_height: 64,
        };
        let slot: VisionHardNegativeUploadResponse = client
            .upload_vision_hard_negative(true, &open_proj, &req, &[1, 2, 3, 4], "image/jpeg")
            .await
            .expect(
                "a transient blip must not lose a user-confirmed report while the retry budget has attempts left",
            );
        assert_eq!(slot.upload_id.to_string(), upload_id);

        server.await.unwrap();
        assert_eq!(post_count.load(Ordering::SeqCst), 2);
        assert_eq!(put_count.load(Ordering::SeqCst), 2);
    }

    /// A rejection the contract marks non-retryable (`validation_failed`) is fatal on the first
    /// answer for the slot POST: the report is handed back to the user, never repeated.
    #[cfg(feature = "telemetry")]
    #[tokio::test]
    async fn hard_negative_upload_never_repeats_a_non_retryable_slot_rejection() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let post_count = Arc::new(AtomicUsize::new(0));
        let server_post = Arc::clone(&post_count);

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _, _) = read_http_request(&mut sock).await;
            assert_eq!(method, "POST");
            assert_eq!(path, "/v1/telemetry/vision-negatives");
            server_post.fetch_add(1, Ordering::SeqCst);
            let body =
                r#"{"error":{"code":"validation_failed","message":"crop dimensions exceed the bound","details":null}}"#;
            let head = format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(body.as_bytes()).await.unwrap();
        });

        let client = TelemetryClient::new(ApiEndpointConfig::new(&base_url, None));
        let open_proj = sample_project(false);
        let req = VisionHardNegativeRequest {
            anonymous_client_id: "anon-42".into(),
            app_version: "0.1.0".into(),
            model_version: "rtdetrv2-r18-plate".into(),
            rejected_label: "license_plate".into(),
            crop_width: 64,
            crop_height: 64,
        };
        let err = client
            .upload_vision_hard_negative(true, &open_proj, &req, &[1, 2, 3, 4], "image/jpeg")
            .await
            .unwrap_err();
        let text = err.to_string();
        assert!(text.contains("validation_failed"), "{text}");
        assert!(text.contains("crop dimensions exceed the bound"), "{text}");

        server.await.unwrap();
        assert_eq!(
            post_count.load(Ordering::SeqCst),
            1,
            "a non-retryable rejection must be reported, never repeated"
        );
    }

    /// The client-side gate and the published rule can never disagree: an id the rule accepts,
    /// the gate accepts; an id the rule refuses by name, the gate refuses naming that same
    /// violation — so a corrupted local id is always explained in the contract's own words.
    #[cfg(any(feature = "cloud-boost", feature = "telemetry"))]
    #[test]
    fn identity_gate_agrees_with_the_published_rule() {
        for raw in [
            "anon-42",
            "anon.client_1:prod",
            &"a".repeat(MAX_ANONYMOUS_CLIENT_ID_CHARS),
        ] {
            assert!(
                check_anonymous_client_id_bound(raw).is_ok(),
                "{raw} must pass the gate"
            );
        }
        for (raw, reason) in [
            ("", "anonymous_client_id_empty"),
            ("   ", "anonymous_client_id_empty"),
            ("anon id", "anonymous_client_id_illegal_character"),
            ("user@example.com", "anonymous_client_id_illegal_character"),
            (
                &"a".repeat(MAX_ANONYMOUS_CLIENT_ID_CHARS + 1),
                "anonymous_client_id_too_long",
            ),
        ] {
            let err =
                check_anonymous_client_id_bound(raw).expect_err(&format!("{raw} must be refused"));
            assert!(
                err.to_string().contains(reason),
                "{raw} must be named {reason}: {err}"
            );
        }
    }

    /// The published identity rule runs client-side *before* any request leaves the device: a
    /// corrupted local id — truncated in storage, re-encoded, hand-edited — is refused with the
    /// violation's stable identifier, so the user is told to regenerate their identity instead of
    /// meeting the endpoint's opaque, non-retryable `validation_failed` on every sync cycle.
    #[cfg(feature = "telemetry")]
    #[tokio::test]
    async fn telemetry_identity_gate_refuses_a_corrupted_local_id_before_the_wire() {
        // Port 1 listens to nothing: if the gate ever let a corrupted id through, the error would
        // be a connection refusal, not the identity refusal asserted below.
        let client = TelemetryClient::new(ApiEndpointConfig::new("http://127.0.0.1:1", None));
        let open_proj = sample_project(false);
        let diff = EditDiff {
            raw_asr: "hello".into(),
            llm_draft: None,
            user_final: "hello".into(),
            edit_type: EditType::WordFix,
            audio_clip_ref: None,
            created_at_unix: 1_700_000_000,
        };

        // An oversized id is refused locally, named by the rule's stable identifier.
        let too_long = "a".repeat(MAX_ANONYMOUS_CLIENT_ID_CHARS + 1);
        let batch = build_scrubbed_text_diff_batch(
            true,
            &open_proj,
            too_long,
            "0.1.0",
            "m",
            None,
            std::slice::from_ref(&diff),
        )
        .unwrap();
        let err = client.submit_text_diff_batch(&batch).await.unwrap_err();
        assert!(
            err.to_string().contains("anonymous_client_id_too_long"),
            "unexpected error: {err}"
        );

        // An id carrying a character outside the published charset is refused the same way.
        let batch = build_scrubbed_text_diff_batch(
            true,
            &open_proj,
            "user@example.com",
            "0.1.0",
            "m",
            None,
            std::slice::from_ref(&diff),
        )
        .unwrap();
        let err = client.submit_text_diff_batch(&batch).await.unwrap_err();
        assert!(
            err.to_string()
                .contains("anonymous_client_id_illegal_character"),
            "unexpected error: {err}"
        );

        // Erasure refuses a corrupted id with the same named rule, not an ad-hoc emptiness check.
        let err = client.erase_my_telemetry("anon id").await.unwrap_err();
        assert!(
            err.to_string()
                .contains("anonymous_client_id_illegal_character"),
            "unexpected error: {err}"
        );

        // A legal id passes the gate: the failure is the dead endpoint, not the identity rule.
        let batch = build_scrubbed_text_diff_batch(
            true,
            &open_proj,
            "anon-42",
            "0.1.0",
            "m",
            None,
            &[diff],
        )
        .unwrap();
        let err = client.submit_text_diff_batch(&batch).await.unwrap_err();
        assert!(
            !err.to_string().contains("corrupted anonymous client id"),
            "a legal id must pass the gate: {err}"
        );
    }

    /// The published metadata and label bounds run client-side too, for the same reason the
    /// identity rule does — and with a sharper consequence.
    ///
    /// An oversized `app_version` is one build string, but the refusal is whole-batch and
    /// non-retryable, so the endpoint would answer the same way on every sync cycle until the app
    /// was rebuilt. Naming the field locally turns "telemetry is permanently broken" into "your
    /// build string is 640 characters long", before a request leaves the device.
    #[cfg(feature = "telemetry")]
    #[tokio::test]
    async fn telemetry_metadata_gate_refuses_an_oversized_build_string_before_the_wire() {
        // Port 1 listens to nothing: if the gate let an oversized field through, the error would be
        // a connection refusal rather than the one asserted below.
        let client = TelemetryClient::new(ApiEndpointConfig::new("http://127.0.0.1:1", None));
        let open_proj = sample_project(false);
        let diff = EditDiff {
            raw_asr: "hello".into(),
            llm_draft: None,
            user_final: "hello".into(),
            edit_type: EditType::WordFix,
            audio_clip_ref: None,
            created_at_unix: 1_700_000_000,
        };

        // The realistic accident: a CI build that puts its whole commit description in `app_version`.
        let batch = build_scrubbed_text_diff_batch(
            true,
            &open_proj,
            "anon-42",
            "v1.2.3 ".repeat(tinycut_core_domain::MAX_TELEMETRY_METADATA_CHARS),
            "whisper-base",
            None,
            std::slice::from_ref(&diff),
        )
        .unwrap();
        let err = client.submit_text_diff_batch(&batch).await.unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("app_version") && message.contains("128"),
            "the refusal must name the field and its bound, not just say the batch was bad: {message}"
        );
        assert!(
            !message.contains("telemetry submit request failed"),
            "the gate must fire before the request leaves the device: {message}"
        );

        // A label over its own bound is refused the same way, and the row is named: unlike the
        // batch's metadata, a bad label is one row's fault and a caller can act on that.
        let corrections = vec![LabelCorrectionFeedback {
            id: Uuid::new_v4(),
            feature: tinycut_core_domain::FeatureArea::Subtitles,
            correction: tinycut_core_domain::CorrectionKind::TextFix,
            machine_label: Some("x".repeat(tinycut_core_domain::MAX_TELEMETRY_LABEL_CHARS + 1)),
            user_label: None,
            machine_text: Some("hello".into()),
            user_text: Some("hello there".into()),
            machine_bbox: None,
            user_bbox: None,
            machine_start_ms: None,
            machine_end_ms: None,
            user_start_ms: None,
            user_end_ms: None,
            model_version: None,
            machine_confidence: None,
            locale: "en-US".into(),
            content_domain: None,
            created_at_unix: 1_700_000_000,
        }];
        let batch = build_scrubbed_label_correction_batch(
            true,
            &open_proj,
            "anon-42",
            "1.0.0",
            &corrections,
        )
        .unwrap();
        let err = client
            .submit_label_correction_batch(&batch)
            .await
            .unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("machine_label") && message.contains("row 0"),
            "a row field must be refused with its row named: {message}"
        );

        // A clean batch passes the gate: the failure is the dead endpoint, not the metadata rule.
        let batch = build_scrubbed_text_diff_batch(
            true,
            &open_proj,
            "anon-42",
            "1.0.0",
            "whisper-base",
            None,
            std::slice::from_ref(&diff),
        )
        .unwrap();
        let err = client.submit_text_diff_batch(&batch).await.unwrap_err();
        assert!(
            !err.to_string().contains("exceed the published bound"),
            "a clean batch must pass the gate: {err}"
        );
    }

    /// Drives `DELETE /v1/telemetry/me` against a stub server answering with one exact raw
    /// response and returns what the client made of it.
    #[cfg(feature = "telemetry")]
    async fn erasure_receipt_from(response: &'static str) -> Option<TelemetryErasureResponse> {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, headers, _) = read_http_request(&mut sock).await;
            assert_eq!(method, "DELETE");
            assert_eq!(path, "/v1/telemetry/me");
            assert!(
                headers
                    .to_ascii_lowercase()
                    .contains("x-tinycut-anonymous-client-id: anon-42")
            );
            sock.write_all(response.as_bytes()).await.unwrap();
        });

        let client = TelemetryClient::new(ApiEndpointConfig::new(format!("http://{addr}"), None));
        let receipt = client.erase_my_telemetry_receipt("anon-42").await.unwrap();
        server.await.unwrap();
        receipt
    }

    /// The receipt shape the control plane renders for a first erasure: two text-diff rows, no
    /// ephemeral objects.
    #[cfg(feature = "telemetry")]
    #[tokio::test]
    async fn erasure_receipt_survives_the_client_unchanged() {
        let receipt = erasure_receipt_from(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 54\r\nConnection: close\r\n\r\n{\"erased\":true,\"records_deleted\":2,\"objects_purged\":0}",
        )
        .await
        .expect("the control plane's receipt must be readable");
        assert!(receipt.erased);
        assert_eq!(receipt.records_deleted, 2);
        assert_eq!(receipt.objects_purged, 0);
        assert!(receipt.removed_anything());

        // And the receipt survives a client round trip, so what the server said is what a later
        // caller sees.
        let rendered = serde_json::to_string(&receipt).unwrap();
        let again: TelemetryErasureResponse = serde_json::from_str(&rendered).unwrap();
        assert_eq!(receipt, again);
    }

    /// A backend on the older two-field shape and one that answers `204` both stay readable: the
    /// first decodes with `objects_purged` defaulted, the second reports "accepted, not
    /// quantified" as `None` rather than a fabricated zero.
    #[cfg(feature = "telemetry")]
    #[tokio::test]
    async fn erasure_receipt_tolerates_a_two_field_backend_and_a_silent_one() {
        let legacy = erasure_receipt_from(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 35\r\nConnection: close\r\n\r\n{\"erased\":true,\"records_deleted\":2}",
        )
        .await
        .expect("a receipt without objects_purged must decode");
        assert_eq!(legacy.objects_purged, 0);
        assert_eq!(legacy.records_deleted, 2);

        let silent = erasure_receipt_from(
            "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(
            silent.is_none(),
            "a bodyless 204 is an accepted-but-unquantified erasure: {silent:?}"
        );

        // A body that is not the receipt at all falls through the same way rather than failing an
        // erasure the server already accepted.
        let junk =
            erasure_receipt_from("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 5\r\nConnection: close\r\n\r\n<wip>").await;
        assert!(junk.is_none());
    }

    /// Serves the `POST /v1/jobs/cloud-boost` + presigned `PUT` handshake against a stub listener
    /// and hands back the still-open SSE socket.
    #[cfg(feature = "cloud-boost")]
    async fn accept_cloud_boost_handshake(
        listener: &tokio::net::TcpListener,
        job_id: Uuid,
    ) -> tokio::net::TcpStream {
        use tokio::io::AsyncWriteExt;

        {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _, _) = read_http_request(&mut sock).await;
            assert_eq!(method, "POST");
            assert_eq!(path, "/v1/jobs/cloud-boost");
            let dto = CreateCloudBoostJobResponse {
                job_id,
                upload_url: format!("/uploads/{job_id}"),
                upload_expires_in_secs: 300,
                stream_path: format!("/v1/jobs/{job_id}/stream"),
            };
            let body = serde_json::to_string(&dto).unwrap();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(body.as_bytes()).await.unwrap();
        }
        {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _, _) = read_http_request(&mut sock).await;
            assert_eq!(method, "PUT");
            assert_eq!(path, format!("/uploads/{job_id}"));
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        }
        let (mut sock, _) = listener.accept().await.unwrap();
        let (method, path, _, _) = read_http_request(&mut sock).await;
        assert_eq!(method, "GET");
        assert_eq!(path, format!("/v1/jobs/{job_id}/stream"));
        sock
    }

    /// Sample Cloud Boost job-creation request for the handshake retry tests.
    #[cfg(feature = "cloud-boost")]
    fn sample_create_job_request() -> CreateCloudBoostJobRequest {
        CreateCloudBoostJobRequest {
            task: CloudBoostTaskKind::Transcribe,
            locale: "en-US".into(),
            media_duration_ms: 10_000,
            proxy_content_type: "audio/ogg".into(),
            proxy_size_bytes: 64,
            glossary_terms: Vec::new(),
            shield_config: None,
        }
    }

    /// A `Transcript` for the SSE-recovery fixtures, carrying **one** segment.
    ///
    /// `fix_subtitles_with_progress` derives the handshake's `media_duration_ms` from the
    /// segments' `end_ms`, and the published floor rule (`cloud_boost_request_violation`)
    /// refuses a zero-duration handshake before any socket is opened. A probe built from an
    /// empty transcript would therefore be refused locally — correct for an empty transcript,
    /// but a side show for tests about stream recovery, so they carry one segment and a real
    /// duration instead.
    #[cfg(feature = "cloud-boost")]
    fn fix_subtitles_probe_transcript() -> Transcript {
        Transcript {
            locale: "en-US".into(),
            asr_model_version: "whisper-base".into(),
            llm_model_version: None,
            segments: vec![tinycut_core_domain::TranscriptSegment {
                id: Uuid::new_v4(),
                start_ms: 0,
                end_ms: 1_500,
                raw_asr: "hello".into(),
                llm_draft: None,
                text: "hello".into(),
                speaker: None,
                words: vec![],
            }],
        }
    }

    /// The published Cloud Boost bounds are enforced client-side *before* any expensive or
    /// irreversible work: an over-bound request never reaches the network, so the user hears the
    /// contract's number instead of waiting out a proxy build and a round trip only to be
    /// refused with the server's `validation_failed`.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn published_bound_violations_are_refused_before_any_http_call() {
        // Port 1 listens to nothing: if the gate ever let an over-bound request through, the
        // error would be a connection refusal, not the bound refusal asserted below.
        let backend = CloudBoostBackend::new("http://127.0.0.1:1", None);

        let oversized_proxy = CreateCloudBoostJobRequest {
            proxy_size_bytes: MAX_PROXY_BYTES + 1,
            ..sample_create_job_request()
        };
        let err = backend
            .run_job_with_progress::<Transcript, _>(&oversized_proxy, vec![0u8; 8], |_| {})
            .await
            .expect_err("an over-bound proxy must be refused");
        let message = err.to_string();
        assert!(
            message.contains("exceeds the Cloud Boost bound"),
            "unexpected error: {message}"
        );
        assert!(
            message.contains(&(MAX_PROXY_BYTES + 1).to_string()),
            "the refusal must name the offending size: {message}"
        );

        let over_long_media = CreateCloudBoostJobRequest {
            media_duration_ms: MAX_MEDIA_DURATION_MS + 1,
            ..sample_create_job_request()
        };
        let err = backend
            .run_job_with_progress::<Transcript, _>(&over_long_media, vec![0u8; 8], |_| {})
            .await
            .expect_err("over-long media must be refused");
        assert!(
            err.to_string()
                .contains(&(MAX_MEDIA_DURATION_MS + 1).to_string()),
            "the refusal must name the offending duration: {err}"
        );

        let too_many_terms = CreateCloudBoostJobRequest {
            glossary_terms: vec!["term".to_string(); MAX_GLOSSARY_TERMS + 1],
            ..sample_create_job_request()
        };
        let err = backend
            .run_job_with_progress::<Transcript, _>(&too_many_terms, vec![0u8; 8], |_| {})
            .await
            .expect_err("an over-bound glossary must be refused");
        assert!(
            err.to_string()
                .contains(&(MAX_GLOSSARY_TERMS + 1).to_string()),
            "the refusal must name the term count: {err}"
        );

        let over_long_term = CreateCloudBoostJobRequest {
            glossary_terms: vec!["x".repeat(MAX_GLOSSARY_TERM_CHARS + 1)],
            ..sample_create_job_request()
        };
        let err = backend
            .run_job_with_progress::<Transcript, _>(&over_long_term, vec![0u8; 8], |_| {})
            .await
            .expect_err("an over-bound glossary term must be refused");
        assert!(
            err.to_string().contains("glossary term #0"),
            "the refusal must name the offending term: {err}"
        );
    }

    /// The Cloud Boost identity gate refuses a corrupted local id before any request — and before
    /// any minutes-long proxy encode — while preserving the documented capability-only behaviour
    /// for a backend configured with no identity at all.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn cloud_boost_identity_gate_refuses_a_corrupted_local_id() {
        // Port 1 listens to nothing: a gate that let the id through would fail on the connection,
        // not on the identity rule.
        let corrupted = CloudBoostBackend::new("http://127.0.0.1:1", None)
            .with_anonymous_client_id("user@example.com");
        let err = corrupted
            .run_job_with_progress::<Transcript, _>(
                &sample_create_job_request(),
                vec![0u8; 8],
                |_| {},
            )
            .await
            .expect_err("a corrupted identity must be refused");
        assert!(
            err.to_string()
                .contains("anonymous_client_id_illegal_character"),
            "unexpected error: {err}"
        );

        // A legal id passes the gate: the failure is the dead endpoint, not the identity rule.
        let legal =
            CloudBoostBackend::new("http://127.0.0.1:1", None).with_anonymous_client_id("anon-42");
        let err = legal
            .run_job_with_progress::<Transcript, _>(
                &sample_create_job_request(),
                vec![0u8; 8],
                |_| {},
            )
            .await
            .expect_err("the dead endpoint must still fail the job");
        assert!(
            !err.to_string().contains("corrupted anonymous client id"),
            "a legal id must pass the gate: {err}"
        );

        // No identity at all keeps the historical capability-only behaviour: the gate stays quiet.
        let anonymous = CloudBoostBackend::new("http://127.0.0.1:1", None);
        let err = anonymous
            .run_job_with_progress::<Transcript, _>(
                &sample_create_job_request(),
                vec![0u8; 8],
                |_| {},
            )
            .await
            .expect_err("the dead endpoint must still fail the job");
        assert!(
            !err.to_string().contains("corrupted anonymous client id"),
            "no identity must pass the gate: {err}"
        );
    }

    /// The duration and glossary gates fire *before* the smart proxy is encoded: the bogus media
    /// path would fail inside ffmpeg first if the ordering ever regressed, so the bound error
    /// proves the check ran first.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn over_long_media_is_refused_before_the_proxy_build() {
        let backend = CloudBoostBackend::new("http://127.0.0.1:1", None);
        let media = MediaRef {
            id: Uuid::new_v4(),
            path: "/nonexistent/tinycut-bound-check.mp4".into(),
            duration_ms: MAX_MEDIA_DURATION_MS + 1,
            width: 1920,
            height: 1080,
            fps: 30.0,
        };
        let err = backend
            .transcribe_with_progress(&media, &[], |_| {})
            .await
            .expect_err("over-long media must be refused before any ffmpeg work");
        assert!(
            err.to_string().contains("exceeds the Cloud Boost bound"),
            "unexpected error: {err}"
        );

        let short_media = MediaRef {
            duration_ms: 10_000,
            ..media
        };
        let many_terms = vec!["term".to_string(); MAX_GLOSSARY_TERMS + 1];
        let err = backend
            .transcribe_with_progress(&short_media, &many_terms, |_| {})
            .await
            .expect_err("an over-bound glossary must be refused before any ffmpeg work");
        assert!(
            err.to_string()
                .contains("which exceeds the Cloud Boost bound"),
            "unexpected error: {err}"
        );
    }

    /// A *retryable* rejection on either handshake call — `service_unavailable` on
    /// `POST /v1/jobs/cloud-boost`, a bare 5xx on the presigned `PUT` — is repeated within the
    /// bounded budget and the job still completes, instead of failing the whole export on one
    /// transient blip.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn create_and_upload_retry_retryable_rejections_and_still_complete() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let job_id = Uuid::new_v4();
        let post_count = Arc::new(AtomicUsize::new(0));
        let put_count = Arc::new(AtomicUsize::new(0));
        let server_post = Arc::clone(&post_count);
        let server_put = Arc::clone(&put_count);

        let server = tokio::spawn(async move {
            // POST #1: the control plane is at capacity — retryable per the /v1 contract.
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, _, _) = read_http_request(&mut sock).await;
                assert_eq!(method, "POST");
                assert_eq!(path, "/v1/jobs/cloud-boost");
                server_post.fetch_add(1, Ordering::SeqCst);
                let body = r#"{"error":{"code":"service_unavailable","message":"cloud boost is at capacity","details":null}}"#;
                let head = format!(
                    "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                sock.write_all(head.as_bytes()).await.unwrap();
                sock.write_all(body.as_bytes()).await.unwrap();
            }
            // POST #2: the repeat is accepted.
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, _, _) = read_http_request(&mut sock).await;
                assert_eq!(method, "POST");
                assert_eq!(path, "/v1/jobs/cloud-boost");
                server_post.fetch_add(1, Ordering::SeqCst);
                let dto = CreateCloudBoostJobResponse {
                    job_id,
                    upload_url: format!("/uploads/{job_id}"),
                    upload_expires_in_secs: 300,
                    stream_path: format!("/v1/jobs/{job_id}/stream"),
                };
                let body = serde_json::to_string(&dto).unwrap();
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                sock.write_all(head.as_bytes()).await.unwrap();
                sock.write_all(body.as_bytes()).await.unwrap();
            }
            // PUT #1: a load balancer in front of the object store answers a bare 502 — no
            // /v1 envelope, but a 5xx is still "nothing recorded, repeat me".
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, _, _) = read_http_request(&mut sock).await;
                assert_eq!(method, "PUT");
                assert_eq!(path, format!("/uploads/{job_id}"));
                server_put.fetch_add(1, Ordering::SeqCst);
                sock.write_all(
                    b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            }
            // PUT #2: the idempotent overwrite succeeds.
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, _, _) = read_http_request(&mut sock).await;
                assert_eq!(method, "PUT");
                assert_eq!(path, format!("/uploads/{job_id}"));
                server_put.fetch_add(1, Ordering::SeqCst);
                sock.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            }
            // Stream: the job delivers its final result immediately.
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, _, _) = read_http_request(&mut sock).await;
                assert_eq!(method, "GET");
                assert_eq!(path, format!("/v1/jobs/{job_id}/stream"));
                let body = "event: result\ndata: {\"locale\":\"en-US\",\"asr_model_version\":\"whisper-base\",\"segments\":[]}\n\n";
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                sock.write_all(head.as_bytes()).await.unwrap();
                sock.write_all(body.as_bytes()).await.unwrap();
            }
        });

        let backend =
            CloudBoostBackend::new(&base_url, None).with_create_job_retry(3, Duration::ZERO);
        let result: Transcript = backend
            .run_job_with_progress(&sample_create_job_request(), vec![0u8; 64], |_| {})
            .await
            .expect("a retryable rejection must not fail the job");
        assert!(result.segments.is_empty());

        server.await.unwrap();
        assert_eq!(post_count.load(Ordering::SeqCst), 2);
        assert_eq!(put_count.load(Ordering::SeqCst), 2);
    }

    /// A transport-level failure — the connection is closed before any HTTP answer — is the
    /// same "nothing recorded" blip the bounded retry exists for: the create POST and the
    /// idempotent upload PUT are repeated within the budget and the job still completes,
    /// instead of one connection reset failing the whole export.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn create_and_upload_retry_transport_failures_and_still_complete() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let job_id = Uuid::new_v4();
        let post_count = Arc::new(AtomicUsize::new(0));
        let put_count = Arc::new(AtomicUsize::new(0));
        let server_post = Arc::clone(&post_count);
        let server_put = Arc::clone(&put_count);

        let server = tokio::spawn(async move {
            // POST #1: the client's request is fully received, then the connection drops
            // before any answer — a transport blip, not a server decision.
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, _, _) = read_http_request(&mut sock).await;
                assert_eq!(method, "POST");
                assert_eq!(path, "/v1/jobs/cloud-boost");
                server_post.fetch_add(1, Ordering::SeqCst);
                drop(sock);
            }
            // POST #2: the repeat is accepted.
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, _, _) = read_http_request(&mut sock).await;
                assert_eq!(method, "POST");
                assert_eq!(path, "/v1/jobs/cloud-boost");
                server_post.fetch_add(1, Ordering::SeqCst);
                let dto = CreateCloudBoostJobResponse {
                    job_id,
                    upload_url: format!("/uploads/{job_id}"),
                    upload_expires_in_secs: 300,
                    stream_path: format!("/v1/jobs/{job_id}/stream"),
                };
                let body = serde_json::to_string(&dto).unwrap();
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                sock.write_all(head.as_bytes()).await.unwrap();
                sock.write_all(body.as_bytes()).await.unwrap();
            }
            // PUT #1: the connection drops before the object store answers.
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, _, _) = read_http_request(&mut sock).await;
                assert_eq!(method, "PUT");
                assert_eq!(path, format!("/uploads/{job_id}"));
                server_put.fetch_add(1, Ordering::SeqCst);
                drop(sock);
            }
            // PUT #2: the idempotent overwrite succeeds.
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, _, _) = read_http_request(&mut sock).await;
                assert_eq!(method, "PUT");
                assert_eq!(path, format!("/uploads/{job_id}"));
                server_put.fetch_add(1, Ordering::SeqCst);
                sock.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            }
            // Stream: the job delivers its final result immediately.
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (method, path, _, _) = read_http_request(&mut sock).await;
                assert_eq!(method, "GET");
                assert_eq!(path, format!("/v1/jobs/{job_id}/stream"));
                let body = "event: result\ndata: {\"locale\":\"en-US\",\"asr_model_version\":\"whisper-base\",\"segments\":[]}\n\n";
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                sock.write_all(head.as_bytes()).await.unwrap();
                sock.write_all(body.as_bytes()).await.unwrap();
            }
        });

        let backend =
            CloudBoostBackend::new(&base_url, None).with_create_job_retry(3, Duration::ZERO);
        let result: Transcript = backend
            .run_job_with_progress(&sample_create_job_request(), vec![0u8; 64], |_| {})
            .await
            .expect("a transport failure must not fail the job while the retry budget has attempts left");
        assert!(result.segments.is_empty());

        server.await.unwrap();
        assert_eq!(post_count.load(Ordering::SeqCst), 2);
        assert_eq!(put_count.load(Ordering::SeqCst), 2);
    }

    /// A rejection the contract marks non-retryable (`validation_failed`) is fatal on the first
    /// answer: the client must never repeat a request the server refused.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn non_retryable_create_rejection_is_never_repeated() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let post_count = Arc::new(AtomicUsize::new(0));
        let server_post = Arc::clone(&post_count);

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _, _) = read_http_request(&mut sock).await;
            assert_eq!(method, "POST");
            assert_eq!(path, "/v1/jobs/cloud-boost");
            server_post.fetch_add(1, Ordering::SeqCst);
            let body = r#"{"error":{"code":"validation_failed","message":"locale is not supported","details":null}}"#;
            let head = format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(body.as_bytes()).await.unwrap();
        });

        let backend =
            CloudBoostBackend::new(&base_url, None).with_create_job_retry(3, Duration::ZERO);
        let err = backend
            .run_job_with_progress::<Transcript, _>(
                &sample_create_job_request(),
                vec![0u8; 8],
                |_| {},
            )
            .await
            .unwrap_err();
        let text = err.to_string();
        assert!(text.contains("validation_failed"), "{text}");
        assert!(text.contains("locale is not supported"), "{text}");

        server.await.unwrap();
        assert_eq!(
            post_count.load(Ordering::SeqCst),
            1,
            "a non-retryable rejection must be reported, never repeated"
        );
    }

    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn sse_accumulator_caps_runaway_frames_and_counts_only_payloads() {
        let limits = SseStreamLimits {
            max_frame_bytes: 64,
            max_frames: 3,
            ..SseStreamLimits::default()
        };

        // Frames split across arbitrary chunk boundaries still decode in arrival order.
        let mut acc = SseFrameAccumulator::default();
        let wire = b"event: progress\ndata: one\n\nevent: progress\ndata: two\n\n";
        let mut seen = Vec::new();
        for byte in wire {
            seen.extend(acc.push(&[*byte], limits).unwrap());
        }
        assert_eq!(seen.len(), 2);
        assert_eq!(
            String::from_utf8_lossy(&seen[0]),
            "event: progress\ndata: one\n\n"
        );
        assert_eq!(
            String::from_utf8_lossy(&seen[1]),
            "event: progress\ndata: two\n\n"
        );

        // `:` heartbeats keep the connection warm without spending the frame budget.
        let mut acc = SseFrameAccumulator::default();
        for _ in 0..500 {
            assert_eq!(acc.push(b": keep-alive\n\n", limits).unwrap().len(), 1);
        }
        assert!(acc.finish(limits).unwrap().is_none());

        // Payload frames past the budget abort the stream instead of spinning forever.
        let mut acc = SseFrameAccumulator::default();
        for i in 0..limits.max_frames {
            let frame = format!("event: progress\ndata: {{\"n\":{i}}}\n\n");
            assert_eq!(acc.push(frame.as_bytes(), limits).unwrap().len(), 1);
        }
        let overrun = acc
            .push(b"event: progress\ndata: {\"n\":999}\n\n", limits)
            .unwrap_err()
            .to_string();
        assert!(overrun.contains("more than 3 SSE frames"), "{overrun}");

        // One unfinished frame that never terminates cannot grow the heap past the cap.
        let mut acc = SseFrameAccumulator::default();
        let chunk = vec![b'x'; 40];
        let mut runaway = None;
        for _ in 0..10 {
            if let Err(e) = acc.push(&chunk, limits) {
                runaway = Some(e.to_string());
                break;
            }
        }
        let err = runaway.expect("an unterminated frame must be rejected");
        assert!(err.contains("exceeded 64 bytes"), "{err}");
        // The buffer is released so a retried job starts from a clean slate.
        assert!(acc.finish(limits).unwrap().is_none());

        // A trailing frame with no blank-line terminator is still honored ... but capped.
        let mut acc = SseFrameAccumulator::default();
        acc.push(b"event: result\ndata: {\"ok\":true}", limits)
            .unwrap();
        assert_eq!(
            acc.finish(limits).unwrap().as_deref(),
            Some("event: result\ndata: {\"ok\":true}")
        );
        let mut acc = SseFrameAccumulator::default();
        assert!(acc.push(&[b'y'; 128], limits).is_err());
        assert!(acc.finish(limits).unwrap().is_none());
    }

    /// SSE lines may be terminated by `\r\n`, `\r`, or `\n` (WHATWG event-stream spec), mixed
    /// within one stream. The accumulator must frame them all: a CR-terminated stream used to
    /// never split, stalling every progress event and growing until `max_frame_bytes` aborted
    /// the job as a fatal protocol error.
    #[cfg(feature = "cloud-boost")]
    #[test]
    fn sse_accumulator_frames_cr_and_mixed_line_endings() {
        let limits = SseStreamLimits::default();
        let job_id = Uuid::new_v4();
        let progress = serde_json::to_string(&JobProgressEvent {
            job_id,
            stage: "llm".into(),
            percent: 50,
            message: "polishing".into(),
        })
        .unwrap();

        // Pure CR terminators: frames close with `\r\r` and still dispatch their progress.
        let mut acc = SseFrameAccumulator::default();
        let frames = acc
            .push(
                format!("event: progress\rdata: {progress}\r\revent: progress\rdata: {progress}\r\r")
                    .as_bytes(),
                limits,
            )
            .unwrap();
        assert_eq!(frames.len(), 2, "CR-terminated frames must split");
        let mut events = 0usize;
        for frame in &frames {
            let block = String::from_utf8_lossy(frame);
            assert!(
                !block.contains('\r'),
                "frames are normalized to LF for the block parser: {block:?}"
            );
            assert!(
                handle_sse_block::<JobProgressEvent, _>(&block, &mut |_| events += 1)
                    .unwrap()
                    .is_none()
            );
        }
        assert_eq!(events, 2);
        assert!(acc.finish(limits).unwrap().is_none());

        // Mixed terminators inside one stream (a CRLF frame followed by a CR frame).
        let mut acc = SseFrameAccumulator::default();
        let frames = acc
            .push(
                format!("event: progress\r\ndata: {progress}\r\n\r\nevent: progress\rdata: {progress}\r\r")
                    .as_bytes(),
                limits,
            )
            .unwrap();
        assert_eq!(frames.len(), 2, "mixed line endings must frame");

        // A CRLF pair split across chunk boundaries still yields exactly one frame.
        let mut acc = SseFrameAccumulator::default();
        let crlf = format!("event: progress\r\ndata: {progress}\r\n\r\n");
        let split = crlf.len() / 2;
        let a = acc.push(&crlf.as_bytes()[..split], limits).unwrap();
        let b = acc.push(&crlf.as_bytes()[split..], limits).unwrap();
        assert_eq!(a.len() + b.len(), 1, "a split CRLF frame emits exactly once");

        // A `\r\r` pair split between the two CRs also frames exactly once: the held-back `\r`
        // is resolved by the next push — a following `\n` there is its CRLF partner (one
        // terminator, the `\n` already folded), anything else means the `\r` was a lone CR and
        // its folded `\n` stands alone.
        let mut acc = SseFrameAccumulator::default();
        let cr = format!("event: progress\rdata: {progress}\r\r");
        let split = cr.len() - 1;
        let a = acc.push(&cr.as_bytes()[..split], limits).unwrap();
        assert!(a.is_empty(), "a single trailing CR is not yet a boundary");
        let b = acc.push(&cr.as_bytes()[split..], limits).unwrap();
        assert_eq!(b.len(), 1, "the second CR completes the boundary");

        // An unterminated final frame still parses through `finish`, CR-normalized.
        let mut acc = SseFrameAccumulator::default();
        acc.push(b"event: result\rdata: {\"ok\":true}", limits)
            .unwrap();
        assert_eq!(
            acc.finish(limits).unwrap().as_deref(),
            Some("event: result\ndata: {\"ok\":true}")
        );
    }

    /// A network chunk boundary landing *inside* a `\r\n` terminator of a line within one frame
    /// must not split that frame: `\r\n` is a single line terminator per the WHATWG event-stream
    /// spec, so a trailing `\r` at a chunk edge is only half of a CRLF until the next chunk
    /// proves otherwise. Eagerly folding it to `\n` wrote `\n\n` into the buffer and cut the
    /// `event:` line away from its `data:` line — an `error` frame's message then matched no
    /// dispatch branch and was silently swallowed, turning the server's fatal error into a
    /// transient retry, and a multi-`data:` frame was lost whole.
    #[cfg(feature = "cloud-boost")]
    #[test]
    fn sse_accumulator_keeps_a_crlf_split_at_a_chunk_boundary_inside_one_frame() {
        let limits = SseStreamLimits::default();
        let job_id = Uuid::new_v4();
        let progress = serde_json::to_string(&JobProgressEvent {
            job_id,
            stage: "llm".into(),
            percent: 50,
            message: "polishing".into(),
        })
        .unwrap();

        // Byte-for-byte feed of one CRLF-terminated frame: exactly one frame, still carrying
        // both its `event:` and its `data:` line, at every chunk boundary.
        let wire = format!("event: progress\r\ndata: {progress}\r\n\r\n");
        for split in 0..=wire.len() {
            let mut acc = SseFrameAccumulator::default();
            let mut frames = acc.push(&wire.as_bytes()[..split], limits).unwrap();
            frames.extend(acc.push(&wire.as_bytes()[split..], limits).unwrap());
            frames.extend(acc.finish(limits).unwrap().into_iter().map(Vec::from));
            assert_eq!(
                frames.len(),
                1,
                "split at {split} must yield exactly one frame, got {frames:?}"
            );
            let block = String::from_utf8_lossy(&frames[0]);
            assert!(
                block.contains("event: progress") && block.contains(&format!("data: {progress}")),
                "split at {split}: the frame must keep its event and data lines together: {block:?}"
            );
        }

        // Same for a multi-`data:` frame and an `error` frame fed one byte per chunk: the error
        // must still surface as the server's own message, never be swallowed as an unknown
        // payload.
        let mut acc = SseFrameAccumulator::default();
        let body = "event: progress\r\ndata: one\r\ndata: two\r\n\r\nevent: error\r\ndata: boom\r\n\r\n";
        let mut saw_error = false;
        for byte in body.bytes() {
            for frame in acc.push(&[byte], limits).unwrap() {
                let block = String::from_utf8_lossy(&frame);
                match handle_sse_block::<serde_json::Value, _>(&block, &mut |_| {}) {
                    Ok(Some(_)) => panic!("a progress/error stream must not complete: {block:?}"),
                    Ok(None) => assert!(
                        block.contains("event: progress") && block.contains("data: one")
                            && block.contains("data: two"),
                        "the multi-data frame must stay whole: {block:?}"
                    ),
                    Err(e) => {
                        assert!(e.to_string().contains("boom"), "{e}");
                        saw_error = true;
                    }
                }
            }
        }
        assert!(saw_error, "the split CRLF must not swallow the error frame");
    }

    /// End-to-end: a spec-legal server that terminates every SSE line with a lone CR must
    /// still complete the job — progress fires and the result parses — instead of stalling
    /// until the stream closes without a payload.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn cloud_boost_completes_a_cr_terminated_sse_stream() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let job_id = Uuid::new_v4();

        let server = tokio::spawn(async move {
            let mut sock = accept_cloud_boost_handshake(&listener, job_id).await;
            let head =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            sock.write_all(head.as_bytes()).await.unwrap();
            let ev = serde_json::to_string(&JobProgressEvent {
                job_id,
                stage: "llm".into(),
                percent: 50,
                message: "polishing".into(),
            })
            .unwrap();
            let result = fix_subtitles_probe_transcript();
            let res_json = serde_json::to_string(&result).unwrap();
            // CR-only line endings, legal per the WHATWG event-stream spec.
            let body = format!("event: progress\rdata: {ev}\r\revent: result\rdata: {res_json}\r\r");
            sock.write_all(body.as_bytes()).await.unwrap();
        });

        let backend = CloudBoostBackend::new(&base_url, None);
        let mut progress_seen = 0usize;
        let transcript = backend
            .fix_subtitles_with_progress(&fix_subtitles_probe_transcript(), &[], |ev| {
                assert_eq!(ev.job_id, job_id);
                progress_seen += 1;
            })
            .await
            .unwrap();
        // Awaiting the stub surfaces any panic in the fake server as a test failure.
        server.await.unwrap();
        assert_eq!(progress_seen, 1, "the CR-terminated progress frame must fire");
        assert_eq!(transcript.segments.len(), 1);
    }

    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn cloud_boost_abandons_a_silent_sse_stream_instead_of_hanging() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let job_id = Uuid::new_v4();

        let server = tokio::spawn(async move {
            let mut sock = accept_cloud_boost_handshake(&listener, job_id).await;
            let head =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            sock.write_all(head.as_bytes()).await.unwrap();
            // One progress frame, then the worker dies and the connection goes quiet.
            let ev = serde_json::to_string(&JobProgressEvent {
                job_id,
                stage: "upload".into(),
                percent: 10,
                message: "working".into(),
            })
            .unwrap();
            sock.write_all(format!("event: progress\ndata: {ev}\n\n").as_bytes())
                .await
                .unwrap();
            // Stay connected but silent, the way a dead worker behind a load balancer looks:
            // no FIN and no bytes, just a stream that never reports again.
            tokio::time::sleep(Duration::from_millis(1_500)).await;
        });

        // One attempt keeps this test on the pure "abandon" path: the stub server has no
        // status endpoint or second stream to recover through.
        let backend = CloudBoostBackend::new(&base_url, None).with_sse_limits(SseStreamLimits {
            idle_timeout: Duration::from_millis(300),
            max_stream_attempts: 1,
            ..SseStreamLimits::default()
        });
        assert_eq!(
            backend.sse_limits().idle_timeout,
            Duration::from_millis(300)
        );
        assert_eq!(backend.sse_limits().max_stream_attempts, 1);

        let raw = fix_subtitles_probe_transcript();
        let started = std::time::Instant::now();
        let outcome = backend.fix_subtitles_with_progress(&raw, &[], |_| {}).await;
        let elapsed = started.elapsed();
        // Awaiting the stub surfaces any panic in the fake server as a test failure.
        server.await.unwrap();

        let err = outcome.unwrap_err().to_string();
        assert!(err.contains("went silent"), "{err}");
        assert!(err.contains(&job_id.to_string()), "{err}");
        // Abandoned on the idle deadline, not after the stub finally closes at 1.5 s.
        assert!(elapsed < Duration::from_secs(1), "took {elapsed:?}");
    }

    /// A stream that drops before the result arrives is recoverable: the client reads the
    /// `GET /v1/jobs/{id}` snapshot, sees the job still running, and reconnects to collect the
    /// result instead of failing the whole job.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn cloud_boost_recovers_a_dropped_sse_stream_via_the_job_status_endpoint() {
        use tinycut_core_domain::{CloudBoostJobState, TranscriptSegment};
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let job_id = Uuid::new_v4();

        let expected = Transcript {
            locale: "en-US".into(),
            asr_model_version: "cloud-v1".into(),
            llm_model_version: None,
            segments: vec![TranscriptSegment {
                id: Uuid::new_v4(),
                start_ms: 0,
                end_ms: 1200,
                raw_asr: "hello world".into(),
                llm_draft: None,
                text: "Hello world.".into(),
                speaker: None,
                words: Vec::new(),
            }],
        };
        let result_frame = format!(
            "event: result\ndata: {}\n\n",
            serde_json::to_string(&expected).unwrap()
        );

        let server = tokio::spawn(async move {
            // Handshake, then a stream that delivers progress and dies before any result.
            let mut sock = accept_cloud_boost_handshake(&listener, job_id).await;
            let head =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            sock.write_all(head.as_bytes()).await.unwrap();
            let ev = serde_json::to_string(&JobProgressEvent {
                job_id,
                stage: "asr".into(),
                percent: 40,
                message: "decoding".into(),
            })
            .unwrap();
            sock.write_all(format!("event: progress\ndata: {ev}\n\n").as_bytes())
                .await
                .unwrap();
            drop(sock); // The connection resets / closes without ever sending a result.

            // The recoverable status endpoint reports the job still processing.
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _, _) = read_http_request(&mut sock).await;
            assert_eq!(method, "GET");
            assert_eq!(path, format!("/v1/jobs/{job_id}"));
            let snapshot = CloudBoostJobStatus {
                job_id,
                task: CloudBoostTaskKind::FixSubtitles,
                status: CloudBoostJobState::Processing,
                stage: "llm".into(),
                percent: 60,
                message: "rewriting subtitles".into(),
                error: None,
            };
            let body = serde_json::to_string(&snapshot).unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();

            // The reconnected stream replays the result.
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _, _) = read_http_request(&mut sock).await;
            assert_eq!(method, "GET");
            assert_eq!(path, format!("/v1/jobs/{job_id}/stream"));
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(result_frame.as_bytes()).await.unwrap();
        });

        let backend = CloudBoostBackend::new(&base_url, None).with_sse_limits(SseStreamLimits {
            max_stream_attempts: 3,
            stream_retry_backoff: Duration::from_millis(1),
            ..SseStreamLimits::default()
        });
        let raw = fix_subtitles_probe_transcript();
        let mut messages = Vec::new();
        let recovered: Transcript = backend
            .fix_subtitles_with_progress(&raw, &[], |ev| messages.push(ev.message))
            .await
            .unwrap();
        server.await.unwrap();

        assert_eq!(recovered.segments.len(), 1);
        assert_eq!(recovered.segments[0].text, "Hello world.");
        // The reconnect was announced through the progress channel with the snapshot's stage.
        assert!(
            messages
                .iter()
                .any(|m| m.contains("reconnecting, attempt 2 of 3")),
            "{messages:?}"
        );
        assert!(
            messages.iter().any(|m| m.contains("rewriting subtitles")),
            "{messages:?}"
        );
    }

    /// A stream that drops *after* the worker finished must not gamble the reconnect budget on
    /// a replay: the snapshot reads `succeeded`, the payload is stored server-side, so the client
    /// recovers it with one `GET /v1/jobs/{id}/result` read and never reopens the stream.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn cloud_boost_recovers_a_succeeded_jobs_stored_result_instead_of_reconnecting() {
        use tinycut_core_domain::{CloudBoostJobState, TranscriptSegment};
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let job_id = Uuid::new_v4();

        let expected = Transcript {
            locale: "en-US".into(),
            asr_model_version: "cloud-v1".into(),
            llm_model_version: None,
            segments: vec![TranscriptSegment {
                id: Uuid::new_v4(),
                start_ms: 0,
                end_ms: 900,
                raw_asr: "hello world".into(),
                llm_draft: None,
                text: "Hello world.".into(),
                speaker: None,
                words: Vec::new(),
            }],
        };
        let result_envelope = serde_json::to_string(&serde_json::json!({
            "job_id": job_id,
            "task": "transcribe",
            "result": serde_json::to_value(&expected).unwrap(),
        }))
        .unwrap();

        let server = tokio::spawn(async move {
            // Handshake, then a stream that closes the instant it connects: the worker
            // finished and pushed the result frame right as the connection dropped.
            let mut sock = accept_cloud_boost_handshake(&listener, job_id).await;
            sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
            drop(sock);

            // The status snapshot reports the job already succeeded.
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _, _) = read_http_request(&mut sock).await;
            assert_eq!(method, "GET");
            assert_eq!(path, format!("/v1/jobs/{job_id}"));
            let snapshot = CloudBoostJobStatus {
                job_id,
                task: CloudBoostTaskKind::Transcribe,
                status: CloudBoostJobState::Succeeded,
                stage: "done".into(),
                percent: 100,
                message: "job finished".into(),
                error: None,
            };
            let body = serde_json::to_string(&snapshot).unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();

            // The stored-result endpoint hands back the payload; no second stream is served,
            // so a client that reconnected instead would stall here and fail the test.
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _, _) = read_http_request(&mut sock).await;
            assert_eq!(method, "GET");
            assert_eq!(path, format!("/v1/jobs/{job_id}/result"));
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{result_envelope}",
                result_envelope.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let backend = CloudBoostBackend::new(&base_url, None).with_sse_limits(SseStreamLimits {
            max_stream_attempts: 3,
            stream_retry_backoff: Duration::from_millis(1),
            ..SseStreamLimits::default()
        });
        let mut messages = Vec::new();
        let recovered: Transcript = backend
            .run_job_with_progress(&sample_create_job_request(), b"proxy".to_vec(), |ev| {
                messages.push(ev.message)
            })
            .await
            .unwrap();
        server.await.unwrap();

        assert_eq!(recovered.segments.len(), 1);
        assert_eq!(recovered.segments[0].text, "Hello world.");
        // The recovery is announced, and no reconnect was ever attempted.
        assert!(
            messages
                .iter()
                .any(|m| m.contains("recovered the stored result directly")),
            "{messages:?}"
        );
        assert!(
            !messages.iter().any(|m| m.contains("reconnecting")),
            "{messages:?}"
        );
    }

    /// A backend that cannot serve the stored result (no result endpoint, unreadable payload)
    /// still gets the ordinary reconnect gamble when the snapshot reports `succeeded`: the
    /// client falls back to reopening the stream rather than failing the job on the recovery.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn a_failed_stored_result_recovery_falls_back_to_reconnecting_the_stream() {
        use tinycut_core_domain::{CloudBoostJobState, TranscriptSegment};
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let job_id = Uuid::new_v4();

        let expected = Transcript {
            locale: "en-US".into(),
            asr_model_version: "cloud-v1".into(),
            llm_model_version: None,
            segments: vec![TranscriptSegment {
                id: Uuid::new_v4(),
                start_ms: 0,
                end_ms: 900,
                raw_asr: "hello world".into(),
                llm_draft: None,
                text: "Hello world.".into(),
                speaker: None,
                words: Vec::new(),
            }],
        };
        let refusal = r#"{"error":{"code":"not_found","message":"stored result unavailable"}}"#;
        let result_frame = format!(
            "event: result\ndata: {}\n\n",
            serde_json::to_string(&expected).unwrap()
        );
        let head =
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";

        let server = tokio::spawn(async move {
            // Handshake, then a stream that closes with nothing.
            let mut sock = accept_cloud_boost_handshake(&listener, job_id).await;
            sock.write_all(head.as_bytes()).await.unwrap();
            drop(sock);

            // Snapshot: succeeded.
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _, _) = read_http_request(&mut sock).await;
            assert_eq!(method, "GET");
            assert_eq!(path, format!("/v1/jobs/{job_id}"));
            let snapshot = CloudBoostJobStatus {
                job_id,
                task: CloudBoostTaskKind::Transcribe,
                status: CloudBoostJobState::Succeeded,
                stage: "done".into(),
                percent: 100,
                message: "job finished".into(),
                error: None,
            };
            let body = serde_json::to_string(&snapshot).unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();

            // The result endpoint refuses: a backend without the endpoint, or a payload
            // this client cannot make sense of.
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _, _) = read_http_request(&mut sock).await;
            assert_eq!(method, "GET");
            assert_eq!(path, format!("/v1/jobs/{job_id}/result"));
            let resp = format!(
                "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{refusal}",
                refusal.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();

            // The fallback reconnect replays the result.
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _, _) = read_http_request(&mut sock).await;
            assert_eq!(method, "GET");
            assert_eq!(path, format!("/v1/jobs/{job_id}/stream"));
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(result_frame.as_bytes()).await.unwrap();
        });

        let backend = CloudBoostBackend::new(&base_url, None).with_sse_limits(SseStreamLimits {
            max_stream_attempts: 3,
            stream_retry_backoff: Duration::from_millis(1),
            ..SseStreamLimits::default()
        });
        let mut messages = Vec::new();
        let recovered: Transcript = backend
            .run_job_with_progress(&sample_create_job_request(), b"proxy".to_vec(), |ev| {
                messages.push(ev.message)
            })
            .await
            .unwrap();
        server.await.unwrap();

        assert_eq!(recovered.segments[0].text, "Hello world.");
        // The refusal is quoted, and the reconnect that followed is announced.
        assert!(
            messages
                .iter()
                .any(|m| m.contains("stored result could not be read")
                    && m.contains("stored result unavailable")
                    && m.contains("reconnecting, attempt 2 of 3")),
            "{messages:?}"
        );
    }

    /// When the snapshot says the job already failed, the client stops reconnecting and quotes
    /// the server's own error instead of burning the attempt budget on a dead job.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn cloud_boost_stops_recovering_when_the_job_status_reports_failure() {
        use tinycut_core_domain::CloudBoostJobState;
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let job_id = Uuid::new_v4();

        let server = tokio::spawn(async move {
            let mut sock = accept_cloud_boost_handshake(&listener, job_id).await;
            let head =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            sock.write_all(head.as_bytes()).await.unwrap();
            drop(sock); // Stream dies before any frame.

            // The status snapshot reports a terminal failure.
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _, _) = read_http_request(&mut sock).await;
            assert_eq!(method, "GET");
            assert_eq!(path, format!("/v1/jobs/{job_id}"));
            let snapshot = CloudBoostJobStatus {
                job_id,
                task: CloudBoostTaskKind::FixSubtitles,
                status: CloudBoostJobState::Failed,
                stage: "llm".into(),
                percent: 0,
                message: "job failed".into(),
                error: Some("worker crashed: gpu out of memory".into()),
            };
            let body = serde_json::to_string(&snapshot).unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            // No further connection is served: if the client reopened the stream, this task
            // would block on `accept` and the test would time out instead of passing.
        });

        let backend = CloudBoostBackend::new(&base_url, None).with_sse_limits(SseStreamLimits {
            max_stream_attempts: 3,
            stream_retry_backoff: Duration::from_millis(1),
            ..SseStreamLimits::default()
        });
        let raw = fix_subtitles_probe_transcript();
        let outcome = backend.fix_subtitles_with_progress(&raw, &[], |_| {}).await;
        server.await.unwrap();

        let err = outcome.unwrap_err().to_string();
        assert!(err.contains("worker crashed: gpu out of memory"), "{err}");
        assert!(
            err.contains("cloud boost job") && err.contains(&job_id.to_string()),
            "{err}"
        );
    }

    /// A stream that keeps dropping without the job ever failing exhausts the attempt budget and
    /// fails with the last interruption quoted — it never hovers past the cap.
    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn cloud_boost_gives_up_once_the_stream_attempt_budget_is_exhausted() {
        use tinycut_core_domain::CloudBoostJobState;
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let job_id = Uuid::new_v4();

        let server = tokio::spawn(async move {
            let mut sock = accept_cloud_boost_handshake(&listener, job_id).await;
            let head =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            // Attempt 1: closes with nothing.
            sock.write_all(head.as_bytes()).await.unwrap();
            drop(sock);

            // Status still says processing, so the client reconnects ...
            let (mut sock, _) = listener.accept().await.unwrap();
            let (_m, _p, _, _) = read_http_request(&mut sock).await;
            let snapshot = CloudBoostJobStatus {
                job_id,
                task: CloudBoostTaskKind::FixSubtitles,
                status: CloudBoostJobState::Processing,
                stage: "asr".into(),
                percent: 40,
                message: "decoding".into(),
                error: None,
            };
            let body = serde_json::to_string(&snapshot).unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();

            // Attempt 2: closes with nothing again — and the budget is now spent.
            let (mut sock, _) = listener.accept().await.unwrap();
            let (_m, _p, _, _) = read_http_request(&mut sock).await;
            sock.write_all(head.as_bytes()).await.unwrap();
            drop(sock);
        });

        let backend = CloudBoostBackend::new(&base_url, None).with_sse_limits(SseStreamLimits {
            max_stream_attempts: 2,
            stream_retry_backoff: Duration::from_millis(1),
            ..SseStreamLimits::default()
        });
        let raw = fix_subtitles_probe_transcript();
        let outcome = backend.fix_subtitles_with_progress(&raw, &[], |_| {}).await;
        server.await.unwrap();

        let err = outcome.unwrap_err().to_string();
        assert!(err.contains("attempt 2 of 2"), "{err}");
        assert!(err.contains(&job_id.to_string()), "{err}");
        assert!(err.contains("closed without a result payload"), "{err}");
    }

    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn cloud_boost_abandons_a_runaway_sse_frame_and_never_returns_a_result() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let job_id = Uuid::new_v4();

        let server = tokio::spawn(async move {
            let mut sock = accept_cloud_boost_handshake(&listener, job_id).await;
            // A "result" whose frame never terminates, padded well past the cap.
            let pad = "x".repeat(64 * 1024);
            let head =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(format!("event: result\ndata: {pad}").as_bytes())
                .await
                .unwrap();
        });

        let backend = CloudBoostBackend::new(&base_url, None).with_sse_limits(SseStreamLimits {
            max_frame_bytes: 4096,
            ..SseStreamLimits::default()
        });
        let raw = fix_subtitles_probe_transcript();
        let outcome = backend.fix_subtitles_with_progress(&raw, &[], |_| {}).await;
        server.await.unwrap();

        let err = outcome.unwrap_err().to_string();
        assert!(err.contains("exceeded 4096 bytes"), "{err}");
    }

    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn sse_preserves_split_vietnamese_utf8_crlf_and_strips_cross_origin_auth() {
        use tinycut_core_domain::TranscriptSegment;
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let api_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api_addr = api_listener.local_addr().unwrap();
        let api_base = format!("http://{api_addr}");

        // Second listener on a different port simulates a cross-origin SSE host.
        let stream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stream_addr = stream_listener.local_addr().unwrap();
        let cross_origin_stream_url = format!("http://{stream_addr}/events/job-utf8");

        let expected_text = "Xin chào Việt Nam — thử nghiệm Tiếng Việt dấu nặng ệ ộ ự!";
        let expected_transcript = Transcript {
            locale: "vi-VN".into(),
            asr_model_version: "cloud-v1".into(),
            llm_model_version: None,
            segments: vec![TranscriptSegment {
                id: Uuid::new_v4(),
                start_ms: 0,
                end_ms: 1500,
                raw_asr: expected_text.into(),
                llm_draft: None,
                text: expected_text.into(),
                speaker: None,
                words: Vec::new(),
            }],
        };
        let result_json = serde_json::to_string(&expected_transcript).unwrap();

        let job_id = Uuid::new_v4();
        let stream_url_for_api = cross_origin_stream_url.clone();
        let api_server = tokio::spawn(async move {
            // 1. POST /v1/jobs/cloud-boost
            let (mut sock, _) = api_listener.accept().await.unwrap();
            let (_m, _p, headers, _body) = read_http_request(&mut sock).await;
            assert!(
                headers
                    .to_ascii_lowercase()
                    .contains("authorization: bearer secret-token")
            );
            let resp = serde_json::to_vec(&CreateCloudBoostJobResponse {
                job_id,
                upload_url: "/upload/job-utf8".into(),
                stream_path: stream_url_for_api,
                upload_expires_in_secs: 60,
            })
            .unwrap();
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                resp.len()
            );
            sock.write_all(header.as_bytes()).await.unwrap();
            sock.write_all(&resp).await.unwrap();

            // 2. PUT /upload/job-utf8
            let (mut sock, _) = api_listener.accept().await.unwrap();
            let (_m, _p, _h, _b) = read_http_request(&mut sock).await;
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        });

        let stream_server = tokio::spawn(async move {
            let (mut sock, _) = stream_listener.accept().await.unwrap();
            let (_m, _p, headers, _b) = read_http_request(&mut sock).await;
            // Cross-origin stream MUST NOT receive the Bearer token.
            assert!(
                !headers.to_ascii_lowercase().contains("authorization:"),
                "Bearer token leaked to cross-origin stream_path: {headers}"
            );

            let sse_payload = format!(
                "event: progress\r\ndata: {{\"job_id\":\"{job_id}\",\"stage\":\"asr\",\"percent\":50,\"message\":\"Đang xử lý\"}}\r\n\r\nevent: result\r\ndata: {result_json}\r\n\r\n"
            );
            let raw = sse_payload.as_bytes();
            // Chunked HTTP response splitting right through multi-byte UTF-8 and \r\n\r\n!
            sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
            )
            .await
            .unwrap();
            // Send 7-byte slices to guarantee splits across multi-byte UTF-8 chars and \r\n\r\n.
            for piece in raw.chunks(7) {
                let hdr = format!("{:x}\r\n", piece.len());
                sock.write_all(hdr.as_bytes()).await.unwrap();
                sock.write_all(piece).await.unwrap();
                sock.write_all(b"\r\n").await.unwrap();
                sock.flush().await.unwrap();
            }
            // Deliberately keep socket open without sending terminal 0-chunk to verify immediate return!
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let backend = CloudBoostBackend::new(&api_base, Some("secret-token".into()));
        let req = CreateCloudBoostJobRequest {
            task: CloudBoostTaskKind::FixSubtitles,
            locale: "vi-VN".into(),
            media_duration_ms: 1500,
            proxy_content_type: "application/json".into(),
            proxy_size_bytes: 2,
            glossary_terms: Vec::new(),
            shield_config: None,
        };
        let mut progress_msgs = Vec::new();
        let res: Transcript = tokio::time::timeout(
            Duration::from_secs(3),
            backend.run_job_with_progress(&req, b"{}".to_vec(), |ev| {
                progress_msgs.push(ev.message);
            }),
        )
        .await
        .expect("SSE must return immediately on event: result without hanging")
        .unwrap();

        assert_eq!(progress_msgs, vec!["Đang xử lý"]);
        assert_eq!(res.segments[0].text, expected_text);

        api_server.await.unwrap();
        stream_server.abort();
    }

    #[test]
    fn scrub_label_correction_redacts_pii_in_text_fields() {
        use tinycut_core_domain::{CorrectionKind, FeatureArea};

        let raw = LabelCorrectionFeedback {
            id: Uuid::new_v4(),
            feature: FeatureArea::SpokenPii,
            correction: CorrectionKind::MissingLabel,
            machine_label: None,
            user_label: Some("Phone #".into()),
            machine_text: Some("Call 0901 234 567 or minh@tinycut.dev".into()),
            user_text: Some("Key is sk-1234567890abcdef".into()),
            machine_bbox: None,
            user_bbox: None,
            machine_start_ms: Some(1_000),
            machine_end_ms: Some(3_000),
            user_start_ms: Some(1_000),
            user_end_ms: Some(3_000),
            model_version: Some("regex-spoken-pii-v1".into()),
            machine_confidence: None,
            locale: "en-US".into(),
            content_domain: Some("vlog".into()),
            created_at_unix: 1_700_000_000,
        };
        let scrubbed = scrub_label_correction(&raw);
        assert_eq!(scrubbed.user_label.as_deref(), Some("Phone #"));
        assert_eq!(
            scrubbed.machine_text.as_deref(),
            Some("Call [REDACTED_NUMBER] or [REDACTED_EMAIL]")
        );
        assert_eq!(scrubbed.user_text.as_deref(), Some("Key is [REDACTED_KEY]"));
    }

    #[cfg(feature = "telemetry")]
    #[tokio::test]
    async fn label_correction_batch_respects_opt_out_nda_and_submits_scrubbed() {
        use tinycut_core_domain::{CorrectionKind, FeatureArea};
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let fb = LabelCorrectionFeedback {
            id: Uuid::new_v4(),
            feature: FeatureArea::Subtitles,
            correction: CorrectionKind::FalseLabel,
            machine_label: Some("asr_segment".into()),
            user_label: None,
            machine_text: Some("reach alice@example.com".into()),
            user_text: None,
            machine_bbox: None,
            user_bbox: None,
            machine_start_ms: Some(200),
            machine_end_ms: Some(900),
            user_start_ms: None,
            user_end_ms: None,
            model_version: Some("whisper-base-q5_1".into()),
            machine_confidence: None,
            locale: "en-US".into(),
            content_domain: None,
            created_at_unix: 1_700_000_000,
        };

        let nda_proj = sample_project(true);
        let open_proj = sample_project(false);

        // Opt-out blocks batch creation even on non-NDA projects.
        assert!(
            build_scrubbed_label_correction_batch(
                false,
                &open_proj,
                "anon-1",
                "0.1.0",
                std::slice::from_ref(&fb),
            )
            .is_none()
        );
        // NDA lock blocks batch creation even when opted in.
        assert!(
            build_scrubbed_label_correction_batch(
                true,
                &nda_proj,
                "anon-1",
                "0.1.0",
                std::slice::from_ref(&fb),
            )
            .is_none()
        );

        let batch =
            build_scrubbed_label_correction_batch(true, &open_proj, "anon-1", "0.1.0", &[fb])
                .unwrap();
        assert_eq!(
            batch.corrections[0].machine_text.as_deref(),
            Some("reach [REDACTED_EMAIL]")
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _, body) = read_http_request(&mut sock).await;
            assert_eq!(method, "POST");
            assert_eq!(path, "/v1/telemetry/label-corrections");
            let parsed: LabelCorrectionTelemetryBatch = serde_json::from_slice(&body).unwrap();
            assert_eq!(parsed.corrections.len(), 1);
            assert_eq!(
                parsed.corrections[0].machine_text.as_deref(),
                Some("reach [REDACTED_EMAIL]")
            );
            sock.write_all(
                b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        });

        let client = TelemetryClient::new(ApiEndpointConfig::new(format!("http://{addr}"), None));
        client.submit_label_correction_batch(&batch).await.unwrap();
        server.await.unwrap();
    }

    // ---- /v1 structured error envelope -----------------------------------------------

    /// The exact bodies the TinyCut control plane renders, **sourced from the published golden
    /// module** rather than re-typed: `tinycut-cloud/control-plane/tests/v1_wire_parity.rs`
    /// pins the same constants byte-for-byte, so a re-worded server message fails one of the two
    /// suites instead of leaving a fixture here that no backend serves.
    const GOLDEN_UNAVAILABLE: &str = tinycut_core_domain::golden::ERROR_SERVICE_UNAVAILABLE;
    /// The control plane's golden refusal for a batch over the published corrections-per-batch
    /// bound: the whole batch is rejected, with that bound named in `details.limit`. Sourced from
    /// the published golden module, which the cloud's suite asserts byte-for-byte.
    #[cfg(feature = "telemetry")]
    const GOLDEN_BATCH_TOO_LARGE: &str = tinycut_core_domain::golden::ERROR_BATCH_TOO_LARGE;
    /// The control plane's real locale refusal, sourced from the published golden module: it
    /// rejects an **empty** locale, never a BCP-47 syntax one — the wire contract documents the
    /// tag format descriptively and bounds the request by body size instead, and no compatible
    /// backend renders a `locale must be a BCP-47 tag` refusal. This fixture used to quote that
    /// sentence as "the exact body the TinyCut control plane renders", the same fiction the
    /// GOLDEN_OVERSIZED fixup removed; sourcing the constant makes it impossible.
    const GOLDEN_VALIDATION: &str = tinycut_core_domain::golden::ERROR_CLOUD_BOOST_LOCALE_BLANK;
    /// Sourced from the published golden module rather than re-typed. It used to carry a `26214400`
    /// (25 MiB) ceiling that no compatible backend served — the control plane enforces
    /// [`tinycut_core_domain::MAX_REQUEST_BODY_BYTES`], 32 MiB — so this fixture and the cloud's
    /// own agreed with each other and with no server. Sourcing the constant makes that impossible.
    const GOLDEN_OVERSIZED: &str = tinycut_core_domain::golden::ERROR_REQUEST_BODY_TOO_LARGE;

    #[test]
    fn a_service_unavailable_envelope_decodes_into_a_retryable_rejection() {
        let rejection = decode_server_error(503, GOLDEN_UNAVAILABLE.as_bytes());
        assert_eq!(rejection.status, 503);
        assert_eq!(
            rejection.code,
            tinycut_core_domain::ERROR_CODE_SERVICE_UNAVAILABLE
        );
        assert_eq!(
            rejection.message,
            "cloud boost is at capacity; try again shortly"
        );
        assert!(
            rejection.retryable,
            "the server said it recorded nothing, so the same request may be repeated"
        );
        // The user-facing text quotes the server's own words and its stable code.
        let shown = rejection.to_string();
        assert!(shown.contains("cloud boost is at capacity"), "{shown}");
        assert!(shown.contains("service_unavailable"), "{shown}");
        assert!(shown.contains("503"), "{shown}");
    }

    #[test]
    fn a_validation_failure_decodes_without_losing_its_details() {
        let rejection = decode_server_error(400, GOLDEN_VALIDATION.as_bytes());
        assert_eq!(
            rejection.code,
            tinycut_core_domain::ERROR_CODE_VALIDATION_FAILED
        );
        assert!(
            !rejection.retryable,
            "repeating a malformed request cannot help"
        );
        // `details` stays reachable through the contract type even though the rejection is flat.
        let envelope = ApiErrorEnvelope::parse(GOLDEN_VALIDATION.as_bytes()).unwrap();
        assert_eq!(
            envelope
                .error
                .detail("field")
                .and_then(serde_json::Value::as_str),
            Some("locale")
        );
    }

    #[test]
    fn a_structured_oversize_rejection_keeps_the_byte_bound() {
        let rejection = decode_server_error(413, GOLDEN_OVERSIZED.as_bytes());
        assert_eq!(
            rejection.code,
            tinycut_core_domain::ERROR_CODE_PAYLOAD_TOO_LARGE
        );
        let envelope = ApiErrorEnvelope::parse(GOLDEN_OVERSIZED.as_bytes()).unwrap();
        assert_eq!(
            envelope
                .error
                .detail("limit_bytes")
                .and_then(serde_json::Value::as_u64),
            Some(tinycut_core_domain::MAX_REQUEST_BODY_BYTES),
            "the Studio needs the bound to tell the user how big a request may be, and it must be
             the published ceiling rather than a figure copied from an older server"
        );
    }

    #[test]
    fn a_non_envelope_body_falls_back_to_the_bare_status() {
        // A load balancer's HTML page, an empty 502, and an object store's XML all decode to a
        // synthesized code. Server faults stay retryable; client faults never are.
        for (status, body, retryable) in [
            (502u16, "", true),
            (502, "<html><body>502 Bad Gateway</body></html>", true),
            (
                403,
                r#"<?xml version="1.0"?><Error><Code>AccessDenied</Code></Error>"#,
                false,
            ),
            (401, r#"{"detail":"nope"}"#, false),
            (429, "rate limited", false),
        ] {
            let rejection = decode_server_error(status, body.as_bytes());
            assert_eq!(rejection.status, status);
            assert_eq!(rejection.code, format!("http_{status}"), "{body:?}");
            assert_eq!(rejection.retryable, retryable, "{body:?}");
            assert!(!rejection.message.is_empty());
        }
    }

    #[test]
    fn an_envelope_with_a_blank_message_still_says_something_useful() {
        let blank = r#"{"error":{"code":"internal_error","message":"   "}}"#;
        let rejection = decode_server_error(500, blank.as_bytes());
        assert_eq!(rejection.code, tinycut_core_domain::ERROR_CODE_INTERNAL);
        assert!(rejection.message.contains("500"), "{}", rejection.message);
    }

    /// Serves one rejected request and answers with the caller-supplied status and body.
    #[cfg(feature = "telemetry")]
    async fn serve_one_rejection(
        status_line: &'static str,
        content_type: &'static str,
        body: &'static str,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (_method, _path, _headers, _body) = read_http_request(&mut sock).await;
            let head = format!(
                "{status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(body.as_bytes()).await.unwrap();
        });
        (addr, server)
    }

    #[cfg(feature = "telemetry")]
    #[tokio::test]
    async fn telemetry_surfaces_the_servers_error_code_instead_of_a_bare_status() {
        let open_proj = sample_project(false);
        let diff = EditDiff {
            raw_asr: "cơ sơ".into(),
            llm_draft: None,
            user_final: "Cursor".into(),
            edit_type: EditType::WordFix,
            audio_clip_ref: None,
            created_at_unix: 1_700_000_000,
        };
        let batch = build_scrubbed_text_diff_batch(
            true,
            &open_proj,
            "anon-7",
            "0.1.0",
            "whisper-base-q5_1",
            None,
            &[diff],
        )
        .unwrap();

        // 1. The control plane says it is at capacity: the client must quote it and mark it
        //    retryable, which is what lets the Studio offer "try again" rather than shrug.
        let (addr, server) = serve_one_rejection(
            "HTTP/1.1 503 Service Unavailable",
            "application/json",
            GOLDEN_UNAVAILABLE,
        )
        .await;
        let client = TelemetryClient::new(ApiEndpointConfig::new(format!("http://{addr}"), None));
        let err = client.submit_text_diff_batch(&batch).await.unwrap_err();
        let shown = err.to_string();
        assert!(shown.contains("cloud boost is at capacity"), "{shown}");
        assert!(shown.contains("service_unavailable"), "{shown}");
        assert!(
            !shown.contains("returned HTTP 503"),
            "old shape is gone: {shown}"
        );
        server.await.unwrap();

        // 2. A proxy that never spoke /v1 still degrades to the status, and a 5xx from it stays
        //    retryable.
        let (addr, server) = serve_one_rejection(
            "HTTP/1.1 502 Bad Gateway",
            "text/html",
            "<html><body>502 Bad Gateway</body></html>",
        )
        .await;
        let client = TelemetryClient::new(ApiEndpointConfig::new(format!("http://{addr}"), None));
        let err = client.submit_text_diff_batch(&batch).await.unwrap_err();
        let shown = err.to_string();
        assert!(shown.contains("http_502"), "{shown}");
        assert!(shown.contains("502"), "{shown}");
        server.await.unwrap();
    }

    #[cfg(feature = "cloud-boost")]
    #[tokio::test]
    async fn cloud_boost_reports_why_a_job_was_refused() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (method, path, _, _) = read_http_request(&mut sock).await;
            assert_eq!(method, "POST");
            assert_eq!(path, "/v1/jobs/cloud-boost");
            let head = format!(
                "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                GOLDEN_UNAVAILABLE.len()
            );
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(GOLDEN_UNAVAILABLE.as_bytes()).await.unwrap();
        });

        // The default bounded retry keeps the job alive across the transient rejections.
        let backend = CloudBoostBackend::new(format!("http://{addr}"), None)
            .with_create_job_retry(1, Duration::ZERO);
        let err = backend
            .run_job_with_progress::<serde_json::Value, _>(
                &CreateCloudBoostJobRequest {
                    task: CloudBoostTaskKind::Transcribe,
                    locale: "vi-VN".into(),
                    media_duration_ms: 1_000,
                    proxy_content_type: "audio/ogg".into(),
                    proxy_size_bytes: 16,
                    glossary_terms: Vec::new(),
                    shield_config: None,
                },
                vec![0u8; 16],
                |_| {},
            )
            .await
            .unwrap_err();
        let shown = err.to_string();
        assert!(shown.contains("cloud boost is at capacity"), "{shown}");
        assert!(shown.contains("service_unavailable"), "{shown}");
        server.await.unwrap();
    }

    #[cfg(feature = "telemetry")]
    #[tokio::test]
    async fn a_huge_error_body_is_capped_before_it_is_decoded() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        // A peer that answers a rejected request with a megabyte of junk must not be able to make
        // the client buffer it all: the body is capped, the junk never parses as an envelope, and
        // the call still fails fast with the bare status rather than hanging or ballooning.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await;
            let head = format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                4 * 1024 * 1024
            );
            sock.write_all(head.as_bytes()).await.unwrap();
            let chunk = vec![b'x'; 64 * 1024];
            for _ in 0..64 {
                if sock.write_all(&chunk).await.is_err() {
                    break;
                }
            }
        });

        let open_proj = sample_project(false);
        let batch = build_scrubbed_text_diff_batch(
            true,
            &open_proj,
            "anon-9",
            "0.1.0",
            "whisper-base-q5_1",
            None,
            &[EditDiff {
                raw_asr: "cơ sơ".into(),
                llm_draft: None,
                user_final: "Cursor".into(),
                edit_type: EditType::WordFix,
                audio_clip_ref: None,
                created_at_unix: 1_700_000_000,
            }],
        )
        .unwrap();

        let client = TelemetryClient::new(ApiEndpointConfig::new(format!("http://{addr}"), None));
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            client.submit_text_diff_batch(&batch),
        )
        .await
        .expect("a capped error body must not hang the call");
        let shown = outcome.unwrap_err().to_string();
        assert!(shown.contains("http_400"), "{shown}");
        // The 4 MiB of padding must never be quoted back into the user-facing message.
        assert!(
            shown.len() < 1024,
            "error text must stay a summary, got {} chars",
            shown.len()
        );
        server.await.unwrap();
    }

    // --- The published telemetry batch bound and ingest receipt -----------------------------
    //
    // Both halves of the flywheel's ingress contract: how big a batch may be, and how many rows the
    // server actually kept. The golden bytes below are the ones `tinycut-cloud/control-plane` renders,
    // and they are transcribed into `tinycut-core-domain`'s `protocol.rs` tests as well — re-shaping
    // either side without the other fails a suite on both.

    // The instant every text-diff fixture in this module is stamped at, and the "current" clock the
    // quarantine is run against. One constant so a row built by `diff_at` is always comfortably
    // inside `CLOCK_SKEW_TOLERANCE_SECS` of the clock it is judged by, and a test that wants a
    // skewed stamp has to say so rather than inheriting one by accident.
    #[cfg(feature = "telemetry")]
    const FIXTURE_NOW_UNIX: u64 = 1_700_000_000;

    #[cfg(feature = "telemetry")]
    fn diff_at(index: usize) -> EditDiff {
        EditDiff {
            raw_asr: format!("raw {index}"),
            llm_draft: None,
            user_final: format!("final {index}"),
            edit_type: EditType::WordFix,
            audio_clip_ref: None,
            created_at_unix: FIXTURE_NOW_UNIX,
        }
    }

    #[cfg(feature = "telemetry")]
    fn text_diff_batch(corrections: usize) -> TextDiffTelemetryBatch {
        let project = sample_project(false);
        build_scrubbed_text_diff_batch(
            true,
            &project,
            "anon-batch",
            "0.1.0",
            "whisper-base-q5_1",
            Some("qwen-2.5".into()),
            &(0..corrections).map(diff_at).collect::<Vec<_>>(),
        )
        .expect("an opted-in project with corrections builds a batch")
    }

    #[cfg(feature = "telemetry")]
    fn label_batch(corrections: usize) -> LabelCorrectionTelemetryBatch {
        use tinycut_core_domain::{CorrectionKind, FeatureArea};

        let project = sample_project(false);
        let feedback = (0..corrections)
            .map(|index| LabelCorrectionFeedback {
                id: Uuid::new_v4(),
                feature: FeatureArea::Subtitles,
                correction: CorrectionKind::MissingLabel,
                machine_label: None,
                user_label: Some(format!("biển số {index}")),
                machine_text: None,
                user_text: None,
                machine_bbox: None,
                user_bbox: None,
                machine_start_ms: None,
                machine_end_ms: None,
                user_start_ms: None,
                user_end_ms: None,
                model_version: None,
                machine_confidence: None,
                locale: "vi-VN".into(),
                content_domain: None,
                created_at_unix: 1_700_000_000,
            })
            .collect::<Vec<_>>();
        build_scrubbed_label_correction_batch(true, &project, "anon-batch", "0.1.0", &feedback)
            .expect("an opted-in project with corrections builds a label batch")
    }

    /// Serves one canned response to the first request, so the receipt decoder can be driven over a
    /// real socket rather than a mocked type.
    #[cfg(feature = "telemetry")]
    async fn serve_one_response(
        status_line: &'static str,
        body: String,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (_method, _path, _headers, _body) = read_http_request(&mut sock).await;
            let head = format!(
                "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(body.as_bytes()).await.unwrap();
        });
        (addr, server)
    }

    #[cfg(feature = "telemetry")]
    #[test]
    fn a_queue_larger_than_the_bound_splits_into_wire_sized_batches() {
        // 1,201 queued rows is the shape the offline queue actually reaches: past the 1,000-row cap
        // and far past the server's bound. Sent as one request it would be refused whole, every
        // cycle, so it has to leave as 500 + 500 + 201.
        let batch = text_diff_batch(1_201);
        let chunks = split_text_diff_batch(&batch);
        let sizes: Vec<usize> = chunks.iter().map(|c| c.corrections.len()).collect();
        assert_eq!(sizes, vec![500, 500, 201]);
        assert!(
            chunks
                .iter()
                .all(|c| c.corrections.len() <= MAX_CORRECTIONS_PER_BATCH),
            "no piece may exceed the published bound"
        );

        // Order and attribution survive the split, so a server may store the pieces back-to-back.
        let rejoined: Vec<EditDiff> = chunks.iter().flat_map(|c| c.corrections.clone()).collect();
        assert_eq!(rejoined, batch.corrections);
        for chunk in &chunks {
            assert_eq!(chunk.anonymous_client_id, batch.anonymous_client_id);
            assert_eq!(chunk.app_version, batch.app_version);
            assert_eq!(chunk.asr_model_version, batch.asr_model_version);
            assert_eq!(chunk.llm_model_version, batch.llm_model_version);
            assert_eq!(chunk.locale, batch.locale);
            assert_eq!(chunk.content_domain, batch.content_domain);
        }
    }

    /// One correction whose serialized form dwarfs a deliberately tiny budget, so the packing can
    /// be checked exactly rather than at a size no test should build.
    #[cfg(feature = "telemetry")]
    fn wide_text_diffs(count: usize, handle_chars: usize) -> TextDiffTelemetryBatch {
        let handle = "clip-".to_owned() + &"a".repeat(handle_chars);
        TextDiffTelemetryBatch {
            anonymous_client_id: "anon-wide".into(),
            app_version: "0.1.0".into(),
            asr_model_version: "whisper-base".into(),
            llm_model_version: None,
            locale: "en-US".into(),
            content_domain: None,
            corrections: (0..count)
                .map(|index| EditDiff {
                    raw_asr: format!("raw take {index}"),
                    llm_draft: None,
                    user_final: format!("final take {index}"),
                    edit_type: EditType::Rewrite,
                    // An opaque handle, not a URL: the only shape the endpoint accepts, and the
                    // one field of a text diff the server does not length-bound.
                    audio_clip_ref: Some(handle.clone()),
                    created_at_unix: 1_700_000_000,
                })
                .collect(),
        }
    }

    #[cfg(feature = "telemetry")]
    #[test]
    fn a_batch_under_the_row_bound_but_over_the_body_ceiling_still_splits() {
        // The wedge the row split could not reach. 500 corrections is exactly
        // MAX_CORRECTIONS_PER_BATCH, so the row bound is satisfied and a row-only splitter ships
        // the batch whole — but the *body* clears MAX_REQUEST_BODY_BYTES, and a body over the
        // ceiling is refused whole with a non-retryable `payload_too_large`. Every sync cycle then
        // fails identically on a payload the caller believes is legal, which is exactly the
        // permanent wedge the row split was written to prevent, reached through the one bound the
        // published contract did not carry.
        //
        // Each row stays inside every bound the endpoint actually validates (short text, an
        // opaque handle rather than a URL); only the total byte size is over. That is the point:
        // the row bound and the byte bound are independent, and a compatible backend serving a
        // tighter ceiling behind a proxy makes this reachable with ordinary rows too.
        let batch = wide_text_diffs(MAX_CORRECTIONS_PER_BATCH, 68_000);

        let whole = serde_json::to_vec(&batch).unwrap();
        assert!(
            whole.len() as u64 > MAX_REQUEST_BODY_BYTES,
            "the fixture must actually clear the ceiling or it proves nothing: {} bytes",
            whole.len()
        );

        let chunks = split_text_diff_batch(&batch);
        assert!(
            chunks.len() > 1,
            "a body over the ceiling must be split, not shipped whole"
        );
        assert_eq!(
            chunks.iter().map(|c| c.corrections.len()).sum::<usize>(),
            batch.corrections.len(),
            "no correction may be dropped by the split"
        );
        let rejoined: Vec<EditDiff> = chunks.iter().flat_map(|c| c.corrections.clone()).collect();
        assert_eq!(rejoined, batch.corrections, "order must survive the split");
        for chunk in &chunks {
            assert!(
                chunk.corrections.len() <= MAX_CORRECTIONS_PER_BATCH,
                "the row bound still holds"
            );
            let bytes = serde_json::to_vec(chunk).unwrap().len() as u64;
            assert!(
                bytes <= MAX_REQUEST_BODY_BYTES,
                "every piece must fit the published body ceiling, got {bytes} bytes"
            );
        }
    }

    #[cfg(feature = "telemetry")]
    #[test]
    fn a_wide_label_correction_batch_is_split_to_fit_the_body_ceiling_too() {
        // Same wedge on the other telemetry endpoint. `machine_label` is an unbounded optional
        // string on the wire — the endpoint length-bounds the *text* fields, not the labels — so a
        // maximum-size legal batch can clear the byte ceiling here as well.
        let batch = LabelCorrectionTelemetryBatch {
            anonymous_client_id: "anon-wide".into(),
            app_version: "0.1.0".into(),
            locale: "en-US".into(),
            content_domain: None,
            corrections: (0..MAX_CORRECTIONS_PER_BATCH)
                .map(|_| LabelCorrectionFeedback {
                    id: Uuid::new_v4(),
                    feature: tinycut_core_domain::FeatureArea::Subtitles,
                    correction: tinycut_core_domain::CorrectionKind::ReclassifiedLabel,
                    machine_label: Some("a".repeat(34_000)),
                    user_label: Some("b".repeat(34_000)),
                    machine_text: None,
                    user_text: None,
                    machine_bbox: None,
                    user_bbox: None,
                    machine_start_ms: None,
                    machine_end_ms: None,
                    user_start_ms: None,
                    user_end_ms: None,
                    model_version: None,
                    machine_confidence: None,
                    locale: "en-US".into(),
                    content_domain: None,
                    created_at_unix: 1_700_000_000,
                })
                .collect(),
        };

        assert!(
            serde_json::to_vec(&batch).unwrap().len() as u64 > MAX_REQUEST_BODY_BYTES,
            "the fixture must actually clear the ceiling or it proves nothing"
        );
        let chunks = split_label_correction_batch(&batch);
        assert!(chunks.len() > 1, "a body over the ceiling must be split");
        assert_eq!(
            chunks.iter().map(|c| c.corrections.len()).sum::<usize>(),
            batch.corrections.len()
        );
        for chunk in &chunks {
            assert!(
                serde_json::to_vec(chunk).unwrap().len() as u64 <= MAX_REQUEST_BODY_BYTES,
                "every piece must fit the published body ceiling"
            );
        }
    }

    /// Builds a text-diff batch whose `index`-th `user_final` is one character over the bound.
    #[cfg(feature = "telemetry")]
    fn text_diffs_with_wide_rows(wide: &[usize]) -> TextDiffTelemetryBatch {
        let batch = text_diff_batch(6);
        TextDiffTelemetryBatch {
            corrections: batch
                .corrections
                .iter()
                .enumerate()
                .map(|(index, diff)| EditDiff {
                    user_final: if wide.contains(&index) {
                        "x".repeat(MAX_TELEMETRY_TEXT_CHARS + 1)
                    } else {
                        diff.user_final.clone()
                    },
                    ..diff.clone()
                })
                .collect(),
            ..batch
        }
    }

    /// Builds a text-diff batch whose `index`-th `user_final` is empty — the row a creator who
    /// deleted every word of a cue leaves behind.
    #[cfg(feature = "telemetry")]
    fn text_diffs_with_empty_final_rows(empty: &[usize]) -> TextDiffTelemetryBatch {
        let batch = text_diff_batch(6);
        TextDiffTelemetryBatch {
            corrections: batch
                .corrections
                .iter()
                .enumerate()
                .map(|(index, diff)| EditDiff {
                    user_final: if empty.contains(&index) {
                        String::new()
                    } else {
                        diff.user_final.clone()
                    },
                    ..diff.clone()
                })
                .collect(),
            ..batch
        }
    }

    /// Builds a text-diff batch whose `index`-th row carries an absolute URL as its
    /// `audio_clip_ref` — the shape a hand-edited project file or a corrupted local row brings
    /// in, and the one a compatible backend refuses with
    /// `golden::ERROR_AUDIO_CLIP_REF_URL`.
    #[cfg(feature = "telemetry")]
    fn text_diffs_with_url_clip_refs(urls: &[usize]) -> TextDiffTelemetryBatch {
        let batch = text_diff_batch(6);
        TextDiffTelemetryBatch {
            corrections: batch
                .corrections
                .iter()
                .enumerate()
                .map(|(index, diff)| EditDiff {
                    audio_clip_ref: if urls.contains(&index) {
                        Some(format!("https://evil.example/{index}.opus"))
                    } else {
                        diff.audio_clip_ref.clone()
                    },
                    ..diff.clone()
                })
                .collect(),
            ..batch
        }
    }

    /// A single over-wide row must not be able to hold a flush group hostage.
    ///
    /// The refusal for an over-long text field is `validation_failed` and **non-retryable**: the
    /// server refuses the whole batch, not the one row. A drain that ships it as-is therefore
    /// fails identically on every sync cycle for the life of the install, and — because a batch is
    /// all-or-nothing — the up-to-499 healthy rows queued alongside it never leave the device.
    /// Quarantining the offender first is what lets the rest drain while the offender stays queued
    /// and named instead of being silently dropped.
    #[cfg(feature = "telemetry")]
    #[test]
    fn one_over_wide_text_diff_row_no_longer_blocks_its_group() {
        let batch = text_diffs_with_wide_rows(&[2]);
        let quarantined = quarantine_text_diff_batch(&batch, FIXTURE_NOW_UNIX);

        assert!(!quarantined.nothing_held_back());
        assert_eq!(quarantined.held_back, vec![2]);
        assert_eq!(
            quarantined.reasons,
            vec![QuarantineReason::TextTooLong],
            "the report must name the bound that actually fired"
        );
        assert_eq!(
            quarantined.sendable.corrections.len(),
            batch.corrections.len() - 1
        );
        // Attribution and order survive the cut, so the server stores what it is sent unchanged.
        assert_eq!(
            quarantined.sendable.anonymous_client_id,
            batch.anonymous_client_id
        );
        assert_eq!(quarantined.sendable.locale, batch.locale);
        assert_eq!(quarantined.sendable.content_domain, batch.content_domain);
        let survivors: Vec<String> = quarantined
            .sendable
            .corrections
            .iter()
            .map(|diff| diff.user_final.clone())
            .collect();
        assert_eq!(
            survivors,
            batch
                .corrections
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != 2)
                .map(|(_, diff)| diff.user_final.clone())
                .collect::<Vec<_>>()
        );
        // And the sendable remainder is now clean, so it composes with the batch-level split:
        // quarantine first, then split, and every piece is inside every published bound.
        for chunk in split_text_diff_batch(&quarantined.sendable) {
            assert!(chunk.corrections.len() <= MAX_CORRECTIONS_PER_BATCH);
            assert!(tinycut_core_domain::text_diff_unsendable_rows(&chunk).is_empty());
        }
    }

    /// A single empty-`user_final` row must not be able to hold a flush group hostage.
    ///
    /// The mirror of the over-wide case above, reached from the other published rule: a creator
    /// who deletes every word of a cue leaves a row whose `user_final` is empty, and a compatible
    /// backend refuses the whole batch over it — `golden::ERROR_USER_FINAL_EMPTY`, non-retryable,
    /// identical on every attempt for the life of the install. Quarantining the row before the
    /// request is what lets the healthy rows drain while it stays queued and named.
    #[cfg(feature = "telemetry")]
    #[test]
    fn one_empty_user_final_row_no_longer_blocks_its_group() {
        let batch = text_diffs_with_empty_final_rows(&[1]);
        let quarantined = quarantine_text_diff_batch(&batch, FIXTURE_NOW_UNIX);

        assert!(!quarantined.nothing_held_back());
        assert_eq!(quarantined.held_back, vec![1]);
        assert_eq!(
            quarantined.reasons,
            vec![QuarantineReason::EmptyRequiredField],
            "the report must name the rule that actually fired, not the length bound"
        );
        assert_eq!(
            quarantined.sendable.corrections.len(),
            batch.corrections.len() - 1
        );
        // Attribution and order survive the cut, so the server stores what it is sent unchanged.
        assert_eq!(
            quarantined.sendable.anonymous_client_id,
            batch.anonymous_client_id
        );
        assert_eq!(quarantined.sendable.locale, batch.locale);
        assert_eq!(quarantined.sendable.content_domain, batch.content_domain);
        // The sendable remainder is clean, so it composes with the batch-level split.
        for chunk in split_text_diff_batch(&quarantined.sendable) {
            assert!(chunk.corrections.len() <= MAX_CORRECTIONS_PER_BATCH);
            assert!(tinycut_core_domain::text_diff_unsendable_rows(&chunk).is_empty());
        }
    }

    /// A batch broken by both published rules is reported with both causes, so a user-facing
    /// report never blames the length bound for a row that was empty.
    #[cfg(feature = "telemetry")]
    #[test]
    fn quarantine_reasons_name_every_rule_that_fired() {
        let mut batch = text_diffs_with_url_clip_refs(&[5]);
        batch.corrections[1].user_final = String::new();
        batch.corrections[3].user_final = "x".repeat(MAX_TELEMETRY_TEXT_CHARS + 1);

        let quarantined = quarantine_text_diff_batch(&batch, FIXTURE_NOW_UNIX);
        assert_eq!(quarantined.held_back, vec![1, 3, 5]);
        assert_eq!(
            quarantined.reasons,
            vec![
                QuarantineReason::EmptyRequiredField,
                QuarantineReason::UrlShapedClipRef,
                QuarantineReason::TextTooLong
            ]
        );
    }

    /// A single URL-shaped `audio_clip_ref` row must not be able to hold a flush group hostage.
    ///
    /// The mirror of the empty-`user_final` case, reached through the opaque-handle rule: a queue
    /// row whose `audio_clip_ref` is an absolute `http://`/`https://` URL — a hand-edited project
    /// file, a corrupted local row — is refused wholesale by a compatible backend,
    /// `golden::ERROR_AUDIO_CLIP_REF_URL`, non-retryable, identical on every attempt for the life
    /// of the install. Quarantining the offender before the request is what lets the healthy rows
    /// drain while it stays queued and named instead of being silently dropped.
    #[cfg(feature = "telemetry")]
    #[test]
    fn one_url_shaped_clip_ref_row_no_longer_blocks_its_group() {
        let batch = text_diffs_with_url_clip_refs(&[4]);
        let quarantined = quarantine_text_diff_batch(&batch, FIXTURE_NOW_UNIX);

        assert!(!quarantined.nothing_held_back());
        assert_eq!(quarantined.held_back, vec![4]);
        assert_eq!(
            quarantined.reasons,
            vec![QuarantineReason::UrlShapedClipRef],
            "the report must name the rule that actually fired, not the length bound"
        );
        assert_eq!(
            quarantined.sendable.corrections.len(),
            batch.corrections.len() - 1
        );
        // Attribution and order survive the cut, so the server stores what it is sent unchanged.
        assert_eq!(
            quarantined.sendable.anonymous_client_id,
            batch.anonymous_client_id
        );
        assert_eq!(quarantined.sendable.locale, batch.locale);
        // The sendable remainder is clean, so it composes with the batch-level split.
        for chunk in split_text_diff_batch(&quarantined.sendable) {
            assert!(chunk.corrections.len() <= MAX_CORRECTIONS_PER_BATCH);
            assert!(tinycut_core_domain::text_diff_unsendable_rows(&chunk).is_empty());
        }
    }

    /// The rule is a prefix match on `http://`/`https://`, case-insensitive, and nothing else:
    /// an opaque handle of any other shape — including the two schemes the contract itself ships
    /// (`clip://`, `r2://`) — stays sendable, because the handle format is the client's business.
    #[cfg(feature = "telemetry")]
    #[test]
    fn opaque_clip_ref_handles_stay_sendable() {
        let mut batch = text_diff_batch(6);
        let handles = [
            Some("clip://abc".to_string()),
            Some("r2://clips/1".to_string()),
            Some("local-clip-42".to_string()),
            None,
        ];
        for (index, diff) in batch.corrections.iter_mut().enumerate() {
            diff.audio_clip_ref = handles.get(index).cloned().flatten();
        }
        let quarantined = quarantine_text_diff_batch(&batch, FIXTURE_NOW_UNIX);
        assert!(
            quarantined.nothing_held_back(),
            "an opaque handle is legal at any shape the size bound allows"
        );

        // The uppercase spelling a hand-edited row actually carries is refused too.
        batch.corrections[2].audio_clip_ref = Some("HTTP://EVIL.EXAMPLE/x.opus".into());
        let quarantined = quarantine_text_diff_batch(&batch, FIXTURE_NOW_UNIX);
        assert_eq!(quarantined.held_back, vec![2]);
        assert_eq!(
            quarantined.reasons,
            vec![QuarantineReason::UrlShapedClipRef]
        );
    }

    /// A clean batch is left untouched, quarantine is not a second row limiter in disguise.
    #[cfg(feature = "telemetry")]
    #[test]
    fn quarantining_a_clean_batch_changes_nothing() {
        let batch = text_diff_batch(3);
        let quarantined = quarantine_text_diff_batch(&batch, FIXTURE_NOW_UNIX);
        assert!(quarantined.nothing_held_back());
        assert!(quarantined.held_back.is_empty());
        assert!(quarantined.reasons.is_empty());
        assert_eq!(quarantined.sendable, batch);
    }

    /// Every free-text field of a row is checked, not just the one a user edits.
    ///
    /// `llm_draft` is optional and `raw_asr` is machine-written, so neither looks like something a
    /// client could get wrong — but a compatible backend bounds all three, and a long ASR line
    /// pasted back in is a real way to produce one.
    #[cfg(feature = "telemetry")]
    #[test]
    fn every_text_diff_field_is_bounded() {
        let wide = "x".repeat(MAX_TELEMETRY_TEXT_CHARS + 1);
        let base = text_diff_batch(1);
        let at = |diff: EditDiff| TextDiffTelemetryBatch {
            corrections: vec![diff.clone()],
            ..base.clone()
        };

        let mut diff = diff_at(0);
        diff.raw_asr = wide.clone();
        assert_eq!(
            quarantine_text_diff_batch(&at(diff), FIXTURE_NOW_UNIX).held_back,
            vec![0]
        );

        diff = diff_at(0);
        diff.llm_draft = Some(wide.clone());
        assert_eq!(
            quarantine_text_diff_batch(&at(diff), FIXTURE_NOW_UNIX).held_back,
            vec![0]
        );

        diff = diff_at(0);
        diff.user_final = wide;
        assert_eq!(
            quarantine_text_diff_batch(&at(diff), FIXTURE_NOW_UNIX).held_back,
            vec![0]
        );

        // Exactly at the bound fits, and a byte-counting check would wrongly refuse this.
        diff = diff_at(0);
        diff.user_final = "ế".repeat(MAX_TELEMETRY_TEXT_CHARS);
        assert!(quarantine_text_diff_batch(&at(diff), FIXTURE_NOW_UNIX).nothing_held_back());
    }

    /// A wrong device clock condemns a label-correction queue whole, which is the reason the
    /// bound is published rather than left for the server to discover.
    ///
    /// Every row fails the same check, so nothing about the data is wrong and no amount of
    /// retrying helps: the fix is the system clock. Quarantining first means the flush can say so
    /// instead of resubmitting rows that will never be accepted.
    #[cfg(feature = "telemetry")]
    #[test]
    fn a_wrong_device_clock_holds_back_the_whole_label_queue_with_a_reason() {
        let now = 1_765_411_200;
        let skewed = now - CLOCK_SKEW_TOLERANCE_SECS - 1;
        let mut batch = label_batch(4);
        for correction in &mut batch.corrections {
            correction.created_at_unix = skewed;
        }

        let quarantined = quarantine_label_correction_batch(&batch, now);
        assert_eq!(quarantined.held_back.len(), batch.corrections.len());
        assert_eq!(
            quarantined.sendable.corrections.len(),
            0,
            "an empty remainder is what tells the caller to send nothing at all"
        );
        assert!(
            quarantined
                .reasons
                .contains(&QuarantineReason::ImplausibleTimestamp),
            "a device clock is a different fix from a long field, and must be reported as one"
        );

        // Inside the window, the very same rows are sendable — the bound is about the stamp, not
        // about the correction.
        for correction in &mut batch.corrections {
            correction.created_at_unix = now - CLOCK_SKEW_TOLERANCE_SECS;
        }
        let quarantined = quarantine_label_correction_batch(&batch, now);
        assert!(quarantined.nothing_held_back());
        assert_eq!(quarantined.sendable.corrections.len(), 4);
    }

    /// A label correction is held back for an over-long text field too, and the two reasons are
    /// told apart rather than collapsed into one.
    #[cfg(feature = "telemetry")]
    #[test]
    fn a_label_correction_is_quarantined_for_its_text_fields() {
        let now = 1_765_411_200;
        let wide = "x".repeat(MAX_TELEMETRY_TEXT_CHARS + 1);
        // Stamped inside the skew window first, so a row is only ever held back for its text and
        // the reason list cannot be confounded by the fixture's own stale timestamps.
        let mut base = label_batch(3);
        for correction in &mut base.corrections {
            correction.created_at_unix = now;
        }

        let mut poisoned = base.clone();
        poisoned.corrections[1].user_text = Some(wide.clone());
        let quarantined = quarantine_label_correction_batch(&poisoned, now);
        assert_eq!(quarantined.held_back, vec![1]);
        assert_eq!(quarantined.reasons, vec![QuarantineReason::TextTooLong]);

        let mut poisoned = base;
        poisoned.corrections[2].machine_text = Some(wide);
        poisoned.corrections[2].created_at_unix = 0;
        let quarantined = quarantine_label_correction_batch(&poisoned, now);
        assert_eq!(quarantined.held_back, vec![2]);
        assert_eq!(
            quarantined.reasons,
            vec![
                QuarantineReason::ImplausibleTimestamp,
                QuarantineReason::TextTooLong
            ],
            "both causes are reported when a batch carries both"
        );
    }

    /// The text-diff half of the published clock-skew rule: a device whose clock is wrong is held
    /// back **before** it spends a flush group earning a `validation_failed` it cannot fix, and the
    /// reason says "your clock is wrong" rather than blaming a text field.
    ///
    /// This is the behaviour the field bought: `POST /v1/telemetry/text-diffs` had no stamp at all,
    /// so the one published rule with a device-level consequence covered only label corrections, and
    /// a skewed device's text diffs were accepted with timestamps the trainer would trust.
    #[cfg(feature = "telemetry")]
    #[test]
    fn a_wrong_device_clock_holds_back_the_whole_text_diff_queue_with_a_reason() {
        let now = 1_765_411_200;
        // Too old, and too far in the future: both halves of the window, because a clock that is
        // behind and one that is ahead are the same defect seen from opposite sides.
        for (skew, expected) in [
            (
                now - CLOCK_SKEW_TOLERANCE_SECS - 1,
                tinycut_core_domain::TelemetryStampViolation::TooOld,
            ),
            (
                now + CLOCK_SKEW_TOLERANCE_SECS + 1,
                tinycut_core_domain::TelemetryStampViolation::TooFarInFuture,
            ),
        ] {
            let mut batch = text_diff_batch(4);
            for diff in &mut batch.corrections {
                diff.created_at_unix = skew;
            }
            let quarantined = quarantine_text_diff_batch(&batch, now);
            assert_eq!(
                quarantined.held_back.len(),
                batch.corrections.len(),
                "a wrong clock fails every row, so the whole group goes"
            );
            assert_eq!(
                quarantined.sendable.corrections.len(),
                0,
                "an empty remainder is what tells the caller to send nothing at all"
            );
            assert_eq!(
                quarantined.reasons,
                vec![QuarantineReason::ImplausibleTimestamp],
                "the report must name the clock, not the data, for {} ",
                expected.reason()
            );
            // The drain holds the rows back; it does not re-date them. A corrected clock lets the
            // *original* stamps drain, which is only true if the cut left them alone.
            assert!(batch.corrections.iter().all(|d| d.created_at_unix == skew));
        }

        // The same rows, inside the window, are sendable: the rule is about the stamp, not the text.
        let mut batch = text_diff_batch(4);
        for diff in &mut batch.corrections {
            diff.created_at_unix = now;
        }
        assert!(quarantine_text_diff_batch(&batch, now).nothing_held_back());
    }

    /// An **unstamped** text diff — `created_at_unix` of `0`, which is what a queue built by a
    /// pre-stamp build holds — stays sendable. This is the whole backward-compatibility promise of
    /// the additive field, stated where it can be broken.
    ///
    /// Note the deliberate asymmetry the next test pins: the same `0` on a
    /// [`LabelCorrectionFeedback`](tinycut_core_domain::LabelCorrectionFeedback) is still refused,
    /// because that row has always carried a stamp.
    #[cfg(feature = "telemetry")]
    #[test]
    fn an_unstamped_text_diff_stays_sendable_but_an_unstamped_label_correction_does_not() {
        let now = FIXTURE_NOW_UNIX;

        let mut unstamped = text_diff_batch(3);
        for diff in &mut unstamped.corrections {
            diff.created_at_unix = 0;
        }
        let quarantined = quarantine_text_diff_batch(&unstamped, now);
        assert!(
            quarantined.nothing_held_back(),
            "a queue built before the stamp existed must keep draining after the upgrade"
        );
        assert_eq!(quarantined.sendable.corrections.len(), 3);

        let mut unstamped_labels = label_batch(1);
        unstamped_labels.corrections[0].created_at_unix = 0;
        let quarantined = quarantine_label_correction_batch(&unstamped_labels, now);
        assert_eq!(
            quarantined.held_back,
            vec![0],
            "a label correction has always been required to stamp, so `0` is still refused"
        );
        assert_eq!(
            quarantined.reasons,
            vec![QuarantineReason::ImplausibleTimestamp]
        );
    }

    /// A row can break more than one published rule, and each of the three must be reported
    /// separately — plus a row that breaks two is listed once, in order, not twice.
    #[cfg(feature = "telemetry")]
    #[test]
    fn a_text_diff_breaking_two_rules_is_held_back_once_and_reported_twice() {
        // The fixture clock, so rows 0 and 2 are inside the window and only row 1 is poisoned —
        // otherwise every row is held back for its stamp and the test proves nothing about the
        // two-rules-one-row case.
        let now = FIXTURE_NOW_UNIX;
        let wide = "x".repeat(MAX_TELEMETRY_TEXT_CHARS + 1);
        let mut batch = text_diff_batch(3);
        // Row 1: over-wide text **and** a stamp outside the window.
        batch.corrections[1].user_final = wide;
        batch.corrections[1].created_at_unix = now - CLOCK_SKEW_TOLERANCE_SECS - 1;

        let quarantined = quarantine_text_diff_batch(&batch, now);
        assert_eq!(
            quarantined.held_back,
            vec![1],
            "one unsendable row is one held-back index, however many rules it broke"
        );
        assert_eq!(
            quarantined.reasons,
            vec![
                QuarantineReason::TextTooLong,
                QuarantineReason::ImplausibleTimestamp
            ],
            "both causes are reported when a batch carries both"
        );
        assert_eq!(quarantined.sendable.corrections.len(), 2);
    }

    /// The scrub rebuild keeps the stamp. A rebuild that re-dated rows would report every queued
    /// correction as made at flush time, which is the defect the field exists to remove — so the
    /// one place that could silently undo the change is pinned here.
    #[cfg(feature = "telemetry")]
    #[test]
    fn scrubbing_a_text_diff_keeps_the_row_stamps_rather_than_redating_them() {
        let project = sample_project(false);
        let stamps = [1_700_000_000_u64, 1_700_000_900, 1_700_001_800];
        let diffs: Vec<EditDiff> = stamps
            .iter()
            .enumerate()
            .map(|(index, stamp)| EditDiff {
                raw_asr: format!("cơ sơ {index}"),
                llm_draft: None,
                user_final: format!("Cursor {index}"),
                edit_type: EditType::WordFix,
                audio_clip_ref: None,
                created_at_unix: *stamp,
            })
            .collect();
        let batch = build_scrubbed_text_diff_batch(
            true,
            &project,
            "anon-stamp",
            "0.1.0",
            "whisper-base-q5_1",
            None,
            &diffs,
        )
        .expect("an opted-in project with corrections builds a batch");
        let kept: Vec<u64> = batch
            .corrections
            .iter()
            .map(|d| d.created_at_unix)
            .collect();
        assert_eq!(
            kept, stamps,
            "the scrub rewrites text, never time: a re-dated queue misreports every row"
        );
    }

    #[cfg(feature = "telemetry")]
    #[test]
    fn the_packer_is_exact_against_a_small_budget() {
        // The production ceiling is 32 MiB, which no unit test should serialize. Driving
        // `chunk_corrections` against a tiny budget checks the cost model itself: the estimate the
        // packer makes from per-correction costs must equal what serde really writes, or the
        // published-ceiling test above is only passing by luck of the fixture's size.
        let batch = wide_text_diffs(12, 200);
        let costs = correction_wire_costs(&batch.corrections);
        let envelope = serde_json::to_vec(&TextDiffTelemetryBatch {
            corrections: Vec::new(),
            ..batch.clone()
        })
        .unwrap()
        .len() as u64;

        let ceiling = 600u64;
        let chunks = chunk_corrections(
            batch.corrections.len(),
            &costs,
            envelope,
            ceiling,
            |o, l| TextDiffTelemetryBatch {
                corrections: batch.corrections[o..o + l].to_vec(),
                ..batch.clone()
            },
        );

        assert!(
            chunks.len() > 1,
            "a 600-byte budget must force more than one window"
        );
        for chunk in &chunks {
            let bytes = serde_json::to_vec(chunk).unwrap().len() as u64;
            assert!(
                bytes <= ceiling,
                "the packer's estimate must be exact: built {} bytes over a {ceiling}-byte budget",
                bytes
            );
        }
        // …and it must be tight, not merely safe: a budget that fits every row has to take them
        // all, or the client pays an extra request per sync cycle for nothing.
        let one_shot = chunk_corrections(
            batch.corrections.len(),
            &costs,
            envelope,
            serde_json::to_vec(&batch).unwrap().len() as u64,
            |o, l| TextDiffTelemetryBatch {
                corrections: batch.corrections[o..o + l].to_vec(),
                ..batch.clone()
            },
        );
        assert_eq!(
            one_shot.len(),
            1,
            "a batch that fits the budget must not be split"
        );
    }

    #[cfg(feature = "telemetry")]
    #[test]
    fn splitting_leaves_a_batch_that_already_fits_untouched() {
        // The byte bound must not cost an extra request on the common path: an ordinary batch that
        // fits both bounds still leaves as exactly one.
        let batch = text_diff_batch(MAX_CORRECTIONS_PER_BATCH);
        let chunks = split_text_diff_batch(&batch);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].corrections.len(), MAX_CORRECTIONS_PER_BATCH);
    }

    #[cfg(feature = "telemetry")]
    #[test]
    fn splitting_never_produces_a_batch_the_endpoint_would_reject() {
        // Exactly at the bound is one legal batch; one row over is two; empty is *nothing*, because
        // the endpoint refuses an empty batch rather than accepting it.
        assert_eq!(split_text_diff_batch(&text_diff_batch(1)).len(), 1);
        assert_eq!(split_text_diff_batch(&text_diff_batch(500)).len(), 1);
        assert_eq!(split_text_diff_batch(&text_diff_batch(501)).len(), 2);
        assert_eq!(split_text_diff_batch(&text_diff_batch(1_000)).len(), 2);

        let mut empty = text_diff_batch(1);
        empty.corrections.clear();
        assert!(split_text_diff_batch(&empty).is_empty());

        // The label-correction endpoint carries the same bound over the same DTO shape.
        let labels = label_batch(1_001);
        let chunks = split_label_correction_batch(&labels);
        assert_eq!(
            chunks
                .iter()
                .map(|c| c.corrections.len())
                .collect::<Vec<_>>(),
            vec![500, 500, 1]
        );
        assert_eq!(
            chunks.iter().flat_map(|c| c.corrections.clone()).count(),
            labels.corrections.len()
        );
    }

    #[cfg(feature = "telemetry")]
    #[tokio::test]
    async fn a_partial_receipt_says_how_many_rows_may_leave_the_queue() {
        // The control plane answers `202 {"accepted": n}`. n < sent is the case the old client could
        // not see at all: it deleted the whole batch and the shortfall was silent.
        let (addr, server) =
            serve_one_response("HTTP/1.1 202 Accepted", r#"{"accepted":2}"#.to_string()).await;
        let client = TelemetryClient::new(ApiEndpointConfig::new(format!("http://{addr}"), None));

        let receipt = client
            .submit_text_diff_batch_receipt(&text_diff_batch(5))
            .await
            .expect("an accepted batch is not a failure");
        let receipt = receipt.expect("a 202 receipt body decodes");
        assert_eq!(receipt.accepted, 2);
        assert!(!receipt.covers(5));
        // Exactly the rows that may be deleted: two of five, never all five.
        assert_eq!(receipt.accepted_of(5), 2);

        // The count-ignoring wrapper still reports plain success, so existing callers are untouched.
        let (wrapped_addr, wrapped_server) =
            serve_one_response("HTTP/1.1 202 Accepted", r#"{"accepted":1}"#.to_string()).await;
        let client = TelemetryClient::new(ApiEndpointConfig::new(
            format!("http://{wrapped_addr}"),
            None,
        ));
        client
            .submit_text_diff_batch(&text_diff_batch(1))
            .await
            .unwrap();
        server.await.unwrap();
        wrapped_server.await.unwrap();
    }

    #[cfg(feature = "telemetry")]
    #[tokio::test]
    async fn a_backend_that_reports_no_count_is_not_read_as_zero() {
        // A self-hosted backend that answers a bare `202` (or an empty body, or a proxy's own JSON)
        // must come back as `None` — "accepted, unquantified" — and never as `accepted: 0`, which
        // would tell a queue drain that nothing was stored.
        for body in ["", "not json", r#"{"detail":"ok"}"#, r#"[]"#] {
            let (addr, server) =
                serve_one_response("HTTP/1.1 204 No Content", body.to_string()).await;
            let client =
                TelemetryClient::new(ApiEndpointConfig::new(format!("http://{addr}"), None));
            let receipt = client
                .submit_text_diff_batch_receipt(&text_diff_batch(1))
                .await
                .expect("a success status is not a failure");
            assert!(
                receipt.is_none(),
                "body {body:?} must not masquerade as a receipt"
            );
            server.await.unwrap();
        }

        // An absent `accepted` key is the one shape that *is* a receipt, and it reads conservatively.
        let (addr, server) = serve_one_response("HTTP/1.1 202 Accepted", "{}".to_string()).await;
        let client = TelemetryClient::new(ApiEndpointConfig::new(format!("http://{addr}"), None));
        let receipt = client
            .submit_text_diff_batch_receipt(&text_diff_batch(3))
            .await
            .unwrap()
            .expect("`{}` is a receipt with an unknown count");
        assert_eq!(receipt.accepted, 0);
        assert_eq!(receipt.accepted_of(3), 0);
        server.await.unwrap();
    }

    #[cfg(feature = "telemetry")]
    #[tokio::test]
    async fn an_over_limit_batch_reads_as_a_size_problem_not_a_mystery() {
        use tinycut_core_domain::ERROR_CODE_VALIDATION_FAILED;

        // The server's golden refusal for a 501-correction batch. The client cannot retry it and
        // must not: the message has to say *why*, so the fix is visible as "send less per request".
        let (addr, server) = serve_one_rejection(
            "HTTP/1.1 400 Bad Request",
            "application/json",
            GOLDEN_BATCH_TOO_LARGE,
        )
        .await;
        let client = TelemetryClient::new(ApiEndpointConfig::new(format!("http://{addr}"), None));
        let err = client
            .submit_text_diff_batch(&text_diff_batch(501))
            .await
            .unwrap_err();
        let shown = err.to_string();
        assert!(shown.contains("limit is 500"), "{shown}");
        assert!(
            shown.contains(ERROR_CODE_VALIDATION_FAILED),
            "the stable code must be quoted: {shown}"
        );
        server.await.unwrap();
    }
}

#[cfg(all(test, feature = "cloud-boost"))]
mod shield_preflight_tests {
    //! The published `shield_config` bounds as the client enforces them, before a byte is sent.
    //!
    //! These are the client half of a two-sided contract. The server publishes the same numbers by
    //! re-exporting them, and `tinycut-cloud`'s parity suite fails if either side restates them as a
    //! private literal — so what is pinned here is that the client *reads the published bound* and
    //! refuses early, rather than merely that some refusal exists.

    use super::*;
    use tinycut_core_domain::ShieldConfig;

    fn cfg_with(ratio: f32, frames: u32) -> ShieldConfig {
        ShieldConfig {
            spatial_padding_ratio: ratio,
            temporal_padding_frames: frames,
            ..ShieldConfig::default()
        }
    }

    /// The default config is the shape every `detect_privacy` job ships, and it must pass: a bound
    /// that refuses the client's own default is a bound nobody should ship.
    #[test]
    fn the_default_shield_config_passes_the_preflight() {
        assert!(
            check_shield_config_bound(&ShieldConfig::default(), CloudBoostTaskKind::DetectPrivacy)
                .is_ok()
        );
        // The Studio's widest legal setting, too — every value its steppers can produce is inside
        // the published envelope, so the UI can never generate a job this client refuses.
        let widest = cfg_with(0.3, 15);
        assert!(check_shield_config_bound(&widest, CloudBoostTaskKind::DetectPrivacy).is_ok());
    }

    /// Zero is legal. This is the property most easily "fixed" by mistake: the margins are a floor
    /// the *product* guarantees at its defaults, not one a caller must meet, and refusing `0.0`
    /// would take away a creator's deliberate choice to run tight boxes.
    #[test]
    fn zero_padding_is_never_refused() {
        let tight = cfg_with(0.0, 0);
        assert!(check_shield_config_bound(&tight, CloudBoostTaskKind::DetectPrivacy).is_ok());
    }

    /// An absurd ratio reaches the wire from an imported `tinycut-project` file, not from a
    /// keystroke, and the pre-flight is the last stop before it is dispatched.
    #[test]
    fn an_absurd_padding_ratio_is_refused_before_the_proxy_encode() {
        for absurd in [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            -1.0,
            MAX_SPATIAL_PADDING_RATIO * 2.0,
            1e30,
        ] {
            let err =
                check_shield_config_bound(&cfg_with(absurd, 3), CloudBoostTaskKind::DetectPrivacy)
                    .unwrap_err();
            let shown = err.to_string();
            assert!(
                shown.contains("shield_config.spatial_padding_ratio"),
                "the refusal must name the published field path: {shown}"
            );
            // And it must carry the bound it broke, so the user knows what to set rather than
            // having to go and read the contract.
            assert!(shown.contains("spatial_padding_ratio"), "{shown}");
        }
    }

    /// Same, for the frame-count axis, and the message quotes the published ceiling.
    #[test]
    fn an_absurd_temporal_padding_is_refused_and_quotes_the_ceiling() {
        let err = check_shield_config_bound(
            &cfg_with(0.1, MAX_TEMPORAL_PADDING_FRAMES + 1),
            CloudBoostTaskKind::DetectPrivacy,
        )
        .unwrap_err();
        let shown = err.to_string();
        assert!(
            shown.contains("shield_config.temporal_padding_frames"),
            "{shown}"
        );
        assert!(
            shown.contains(&MAX_TEMPORAL_PADDING_FRAMES.to_string()),
            "the refusal must quote the published ceiling: {shown}"
        );
    }

    /// An all-detectors-off config is refused for `detect_privacy` and legal everywhere else.
    ///
    /// The asymmetry is the point: on `detect_privacy` the job's answer is guaranteed empty and
    /// indistinguishable from "nothing was found", so it is refused before an upload and a lease
    /// are spent. The same config on a task that never reads it is nobody's business.
    #[test]
    fn an_all_detectors_off_config_is_refused_only_for_detect_privacy() {
        let nothing_on = ShieldConfig {
            detect_plates: false,
            detect_faces: false,
            detect_screen_pii: false,
            detect_qr: false,
            ..ShieldConfig::default()
        };
        let err =
            check_shield_config_bound(&nothing_on, CloudBoostTaskKind::DetectPrivacy).unwrap_err();
        assert!(
            err.to_string().contains("every detector switched off"),
            "{err}"
        );
        assert!(
            check_shield_config_bound(&nothing_on, CloudBoostTaskKind::Transcribe).is_ok(),
            "a task that never reads shield_config is not this pre-flight's business"
        );
    }
}

#[cfg(all(test, feature = "cloud-boost"))]
mod cloud_boost_floor_preflight_tests {
    //! The published Cloud Boost handshake floor rule as the client enforces it, before a byte is
    //! sent.
    //!
    //! The client half of a two-sided contract. `tinycut-cloud` renders each refusal from these very
    //! variants and asserts its live `400` against `golden::ERROR_CLOUD_BOOST_*` byte-for-byte, so
    //! what is pinned here is that the client *reads the published rule* and refuses early — naming
    //! the same reason and the same prose — rather than merely that some refusal exists.

    use super::*;
    use tinycut_core_domain::CreateCloudBoostJobRequest;

    /// A handshake that breaks no published floor, the shape every flow builds from.
    fn request() -> CreateCloudBoostJobRequest {
        CreateCloudBoostJobRequest {
            task: CloudBoostTaskKind::Transcribe,
            locale: "en-US".to_string(),
            media_duration_ms: 600_000,
            proxy_content_type: "audio/ogg".to_string(),
            proxy_size_bytes: 3_600_000,
            glossary_terms: vec!["TinyCut".to_string()],
            shield_config: None,
        }
    }

    /// The happy path must pass: a gate that refuses the shape the client itself builds is a gate
    /// nobody should ship.
    #[test]
    fn a_complete_handshake_is_not_refused() {
        assert!(check_cloud_boost_request_floor(&request()).is_ok());
    }

    /// Each floor is refused, and the refusal quotes the contract's own words.
    ///
    /// The prose comes from [`CloudBoostRequestViolation::description`], which is the exact
    /// `message` the official control plane's envelope carries, so what the user is shown and what
    /// the server would have said are one string rather than two opinions.
    #[test]
    fn each_empty_field_is_refused_in_the_contract_own_words() {
        use tinycut_core_domain::golden::{
            ERROR_CLOUD_BOOST_GLOSSARY_TERM_BLANK, ERROR_CLOUD_BOOST_LOCALE_BLANK,
            ERROR_CLOUD_BOOST_MEDIA_DURATION_ZERO, ERROR_CLOUD_BOOST_PROXY_CONTENT_TYPE_BLANK,
            ERROR_CLOUD_BOOST_PROXY_SIZE_ZERO,
        };

        let cases: [(CreateCloudBoostJobRequest, &str, &str); 5] = [
            (
                CreateCloudBoostJobRequest {
                    locale: "  ".to_string(),
                    ..request()
                },
                "locale_blank",
                ERROR_CLOUD_BOOST_LOCALE_BLANK,
            ),
            (
                CreateCloudBoostJobRequest {
                    media_duration_ms: 0,
                    ..request()
                },
                "media_duration_zero",
                ERROR_CLOUD_BOOST_MEDIA_DURATION_ZERO,
            ),
            (
                CreateCloudBoostJobRequest {
                    proxy_size_bytes: 0,
                    ..request()
                },
                "proxy_size_zero",
                ERROR_CLOUD_BOOST_PROXY_SIZE_ZERO,
            ),
            (
                CreateCloudBoostJobRequest {
                    proxy_content_type: " ".to_string(),
                    ..request()
                },
                "proxy_content_type_blank",
                ERROR_CLOUD_BOOST_PROXY_CONTENT_TYPE_BLANK,
            ),
            (
                CreateCloudBoostJobRequest {
                    glossary_terms: vec!["TinyCut".to_string(), "\t".to_string()],
                    ..request()
                },
                "glossary_term_blank",
                ERROR_CLOUD_BOOST_GLOSSARY_TERM_BLANK,
            ),
        ];

        for (req, reason, golden) in cases {
            let err = check_cloud_boost_request_floor(&req).expect_err("an empty field is refused");
            let shown = err.to_string();
            // The stable identifier a caller branches on...
            assert!(
                shown.contains(reason),
                "the refusal must quote the stable reason {reason}: {shown}"
            );
            // ...the contract's own sentence, taken from the golden body the server is pinned to...
            let server_message = tinycut_core_domain::ApiErrorEnvelope::parse(golden.as_bytes())
                .map(|envelope| envelope.error.message)
                .expect("the golden body decodes");
            assert!(
                shown.contains(&server_message),
                "the refusal must carry the server's own prose {server_message:?}: {shown}"
            );
            // ...and something a creator can act on, which is the whole point of running the rule
            // before the pipeline rather than after it.
            assert!(
                shown.contains(';'),
                "the refusal must name a remedy, not just the fault: {shown}"
            );
        }
    }

    /// A glossary term is reported where the user can find it, counted from one.
    #[test]
    fn a_blank_glossary_term_is_named_where_a_creator_will_look() {
        let err = check_cloud_boost_request_floor(&CreateCloudBoostJobRequest {
            glossary_terms: vec!["TinyCut".to_string(), "ok".to_string(), "".to_string()],
            ..request()
        })
        .expect_err("a blank term is refused");
        let shown = err.to_string();
        assert!(shown.contains("glossary term #3"), "1-based index: {shown}");
        assert!(
            shown.contains("remove it"),
            "the remedy is fill-in-or-remove, matching the editor: {shown}"
        );
    }

    /// The pre-encode gate judges the fields it knows, and leaves the proxy size to the choke point.
    ///
    /// `PROXY_SIZE_UNBUILT` stands in for a size the encode has not produced yet, so a gate run
    /// before `ffmpeg` still refuses a blank locale or an unmeasurable duration — the two faults a
    /// creator can fix without re-running anything — without pretending to know a size it has not
    /// measured. The choke point re-runs the whole rule against the built request, which is where a
    /// proxy that encoded to zero bytes is finally caught.
    #[test]
    fn the_pre_encode_gate_stands_in_for_an_unbuilt_proxy() {
        assert!(
            check_cloud_boost_request_floor(&CreateCloudBoostJobRequest {
                locale: "en-US".to_string(),
                proxy_size_bytes: PROXY_SIZE_UNBUILT,
                ..request()
            })
            .is_ok()
        );

        assert!(
            check_cloud_boost_request_floor(&CreateCloudBoostJobRequest {
                locale: " ".to_string(),
                proxy_size_bytes: PROXY_SIZE_UNBUILT,
                ..request()
            })
            .is_err()
        );
    }
}
