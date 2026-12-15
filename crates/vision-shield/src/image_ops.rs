use std::collections::VecDeque;
use tinycut_core_domain::NormalizedBox;

use crate::{FrameDetection, box_iou};

/// Bilinearly resizes an RGBA8 buffer from `(src_w, src_h)` to `(dst_w, dst_h)`.
pub fn resize_rgba_bilinear(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    let required_src = (src_w as usize)
        .saturating_mul(src_h as usize)
        .saturating_mul(4);
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 || src.len() < required_src {
        return Vec::new();
    }
    if src_w == dst_w && src_h == dst_h {
        return src[..required_src].to_vec();
    }

    let mut out = vec![0u8; (dst_w * dst_h * 4) as usize];
    let scale_x = src_w as f32 / dst_w as f32;
    let scale_y = src_h as f32 / dst_h as f32;

    for dy in 0..dst_h {
        let sy = ((dy as f32 + 0.5) * scale_y - 0.5).clamp(0.0, (src_h - 1) as f32);
        let y0 = sy.floor() as u32;
        let y1 = (y0 + 1).min(src_h - 1);
        let wy = sy - y0 as f32;

        for dx in 0..dst_w {
            let sx = ((dx as f32 + 0.5) * scale_x - 0.5).clamp(0.0, (src_w - 1) as f32);
            let x0 = sx.floor() as u32;
            let x1 = (x0 + 1).min(src_w - 1);
            let wx = sx - x0 as f32;

            let i00 = ((y0 * src_w + x0) * 4) as usize;
            let i10 = ((y0 * src_w + x1) * 4) as usize;
            let i01 = ((y1 * src_w + x0) * 4) as usize;
            let i11 = ((y1 * src_w + x1) * 4) as usize;
            let dst_idx = ((dy * dst_w + dx) * 4) as usize;

            for c in 0..4 {
                let top = src[i00 + c] as f32 * (1.0 - wx) + src[i10 + c] as f32 * wx;
                let bot = src[i01 + c] as f32 * (1.0 - wx) + src[i11 + c] as f32 * wx;
                out[dst_idx + c] = (top * (1.0 - wy) + bot * wy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// Crops an RGBA8 sub-region described by `bbox` (clamped to image bounds).
/// Returns `(crop_w, crop_h, crop_rgba)`.
pub fn crop_rgba(src: &[u8], src_w: u32, src_h: u32, bbox: NormalizedBox) -> (u32, u32, Vec<u8>) {
    let required_src = (src_w as usize)
        .saturating_mul(src_h as usize)
        .saturating_mul(4);
    if src_w == 0 || src_h == 0 || src.len() < required_src {
        return (0, 0, Vec::new());
    }
    let x1 = ((bbox.x.clamp(0.0, 1.0) * src_w as f32).floor() as u32).min(src_w - 1);
    let y1 = ((bbox.y.clamp(0.0, 1.0) * src_h as f32).floor() as u32).min(src_h - 1);
    let x2 =
        (((bbox.x + bbox.w).clamp(0.0, 1.0) * src_w as f32).ceil() as u32).clamp(x1 + 1, src_w);
    let y2 =
        (((bbox.y + bbox.h).clamp(0.0, 1.0) * src_h as f32).ceil() as u32).clamp(y1 + 1, src_h);

    let cw = x2 - x1;
    let ch = y2 - y1;
    let mut out = vec![0u8; (cw * ch * 4) as usize];
    for y in 0..ch {
        let src_row = (((y1 + y) * src_w + x1) * 4) as usize;
        let dst_row = ((y * cw) * 4) as usize;
        let len = (cw * 4) as usize;
        out[dst_row..dst_row + len].copy_from_slice(&src[src_row..src_row + len]);
    }
    (cw, ch, out)
}

/// Converts RGBA8 `(w, h)` to NCHW float32 BGR in `[0.0, 255.0]` (expected by OpenCV Zoo YuNet & SFace).
pub fn rgba_to_nchw_bgr_255(rgba: &[u8], w: u32, h: u32) -> Vec<f32> {
    let hw = (w * h) as usize;
    let mut tensor = vec![0.0_f32; 3 * hw];
    for i in 0..hw {
        let off = i * 4;
        tensor[i] = rgba[off + 2] as f32; // B
        tensor[hw + i] = rgba[off + 1] as f32; // G
        tensor[2 * hw + i] = rgba[off] as f32; // R
    }
    tensor
}

/// Converts RGBA8 `(w, h)` to NCHW float32 RGB in `[0.0, 1.0]` (expected by RT-DETRv2).
pub fn rgba_to_nchw_rgb_01(rgba: &[u8], w: u32, h: u32) -> Vec<f32> {
    let hw = (w * h) as usize;
    let mut tensor = vec![0.0_f32; 3 * hw];
    for i in 0..hw {
        let off = i * 4;
        tensor[i] = rgba[off] as f32 / 255.0;
        tensor[hw + i] = rgba[off + 1] as f32 / 255.0;
        tensor[2 * hw + i] = rgba[off + 2] as f32 / 255.0;
    }
    tensor
}

/// Converts RGBA8 `(w, h)` to NCHW float32 RGB in `[-1.0, 1.0]` (expected by PP-OCR rec).
pub fn rgba_to_nchw_rgb_neg1_1(rgba: &[u8], w: u32, h: u32) -> Vec<f32> {
    let hw = (w * h) as usize;
    let mut tensor = vec![0.0_f32; 3 * hw];
    for i in 0..hw {
        let off = i * 4;
        tensor[i] = (rgba[off] as f32 - 127.5) / 127.5;
        tensor[hw + i] = (rgba[off + 1] as f32 - 127.5) / 127.5;
        tensor[2 * hw + i] = (rgba[off + 2] as f32 - 127.5) / 127.5;
    }
    tensor
}

/// Converts RGBA8 `(w, h)` to NCHW float32 RGB normalized with ImageNet mean/std (PP-OCRv4 det).
pub fn rgba_to_nchw_rgb_imagenet(rgba: &[u8], w: u32, h: u32) -> Vec<f32> {
    const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
    const STD: [f32; 3] = [0.229, 0.224, 0.225];
    let hw = (w * h) as usize;
    let mut tensor = vec![0.0_f32; 3 * hw];
    for i in 0..hw {
        let off = i * 4;
        tensor[i] = (rgba[off] as f32 / 255.0 - MEAN[0]) / STD[0];
        tensor[hw + i] = (rgba[off + 1] as f32 / 255.0 - MEAN[1]) / STD[1];
        tensor[2 * hw + i] = (rgba[off + 2] as f32 / 255.0 - MEAN[2]) / STD[2];
    }
    tensor
}

/// Converts RGBA8 `(w, h)` to 8-bit grayscale luma (used by QR code detection).
pub fn rgba_to_luma8(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let hw = (w * h) as usize;
    let mut luma = Vec::with_capacity(hw);
    for i in 0..hw {
        let off = i * 4;
        let r = rgba[off] as u32;
        let g = rgba[off + 1] as u32;
        let b = rgba[off + 2] as u32;
        luma.push(((r * 77 + g * 150 + b * 29) >> 8) as u8);
    }
    luma
}

/// L2-normalizes a feature embedding vector in place.
pub fn l2_normalize(vec: &mut [f32]) {
    let norm = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > 1e-12 {
        for v in vec.iter_mut() {
            *v /= norm;
        }
    }
}

/// Greedy Non-Maximum Suppression sorted by descending confidence.
pub fn nms_detections(mut dets: Vec<FrameDetection>, iou_threshold: f32) -> Vec<FrameDetection> {
    dets.sort_by(|a, b| {
        b.confidence
            .partial_cmp(&a.confidence)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut kept: Vec<FrameDetection> = Vec::new();
    for det in dets {
        let suppressed = kept
            .iter()
            .any(|k| k.kind == det.kind && box_iou(k.bbox, det.bbox) > iou_threshold);
        if !suppressed {
            kept.push(det);
        }
    }
    kept
}

/// Pure-Rust connected-component box extraction over a DBNet probability map `[H * W]`.
/// Returns `(NormalizedBox, mean_score)` pairs expanded slightly for DBNet unclip margin.
pub fn extract_text_boxes_from_prob_map(
    prob_map: &[f32],
    w: usize,
    h: usize,
    bin_thresh: f32,
    box_thresh: f32,
) -> Vec<(NormalizedBox, f32)> {
    if w == 0 || h == 0 || prob_map.len() < w * h {
        return Vec::new();
    }
    let mut visited = vec![false; w * h];
    let mut queue = VecDeque::new();
    let mut boxes = Vec::new();

    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            if visited[idx] || prob_map[idx] < bin_thresh {
                continue;
            }
            visited[idx] = true;
            queue.push_back((x, y));

            let mut min_x = x;
            let mut max_x = x;
            let mut min_y = y;
            let mut max_y = y;
            let mut count = 0usize;
            let mut sum_prob = 0.0_f32;

            while let Some((cx, cy)) = queue.pop_front() {
                let c_idx = cy * w + cx;
                count += 1;
                sum_prob += prob_map[c_idx];
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);

                for (nx, ny) in [
                    (cx.wrapping_sub(1), cy),
                    (cx + 1, cy),
                    (cx, cy.wrapping_sub(1)),
                    (cx, cy + 1),
                ] {
                    if nx < w && ny < h {
                        let n_idx = ny * w + nx;
                        if !visited[n_idx] && prob_map[n_idx] >= bin_thresh {
                            visited[n_idx] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }

            if count < 12 {
                continue;
            }
            let mean_score = sum_prob / count as f32;
            if mean_score < box_thresh {
                continue;
            }

            let bw = (max_x - min_x + 1) as f32;
            let bh = (max_y - min_y + 1) as f32;
            if bw < 6.0 || bh < 4.0 {
                continue;
            }

            let raw_box = NormalizedBox {
                x: min_x as f32 / w as f32,
                y: min_y as f32 / h as f32,
                w: bw / w as f32,
                h: bh / h as f32,
            };
            // DBNet shrinks ground-truth text boxes during training (Vatti unclip expands by
            // roughly 0.45-0.55x of the line height in PIXELS on every side so ascenders/descenders stay intact).
            let pad_y_px = (bh * 0.55).max(2.0);
            let pad_x_px = (bh * 0.45).clamp(2.0, bw * 0.25 + 4.0);
            let pad_y = pad_y_px / h as f32;
            let pad_x = pad_x_px / w as f32;
            let x1 = (raw_box.x - pad_x).clamp(0.0, 1.0);
            let y1 = (raw_box.y - pad_y).clamp(0.0, 1.0);
            let x2 = (raw_box.x + raw_box.w + pad_x).clamp(0.0, 1.0);
            let y2 = (raw_box.y + raw_box.h + pad_y).clamp(0.0, 1.0);
            let unclipped = NormalizedBox {
                x: x1,
                y: y1,
                w: (x2 - x1).max(0.0),
                h: (y2 - y1).max(0.0),
            };
            boxes.push((unclipped, mean_score));
        }
    }
    boxes
}

/// Consumes a leading ISO date / OS clock / log timestamp (e.g. `2026-11-30 14:22`,
/// `2026/11/30T14:22:09.123Z`) from `s` and returns whatever trails it.
///
/// The exemption this powers must never clear more than the timestamp itself: the
/// check used to skip the digit-run scan for the *whole* string whenever it began
/// with a date/time, so a screen showing an OS clock next to a card number or a
/// CCCD (`2026-11-30 14:22 012345678901`) escaped detection entirely. `None` means
/// `s` does not *start* with a recognisable timestamp, so the caller scans all of it.
fn leading_iso_timestamp(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    // Match YYYY-MM-DD or YYYY/MM/DD optionally followed by time HH:MM(:SS(.sss)?Z?)
    if bytes.len() >= 10
        && bytes[0..4].iter().all(|b| b.is_ascii_digit())
        && matches!(bytes[4], b'-' | b'/')
        && bytes[5..7].iter().all(|b| b.is_ascii_digit())
        && bytes[7] == bytes[4]
        && bytes[8..10].iter().all(|b| b.is_ascii_digit())
    {
        let rest = s[10..].trim();
        if rest.is_empty() {
            return Some("");
        }
        let rest = rest
            .strip_prefix('T')
            .or_else(|| rest.strip_prefix('t'))
            .unwrap_or(rest);
        let rb = rest.as_bytes();
        // HH:MM is the required floor of the time part; `:SS`, `.fraction` and a
        // trailing `Z` are consumed when present. Every character consumed here is
        // ASCII, so `pos` is always a valid char boundary for `rest[pos..]`.
        if rb.len() >= 5
            && rb[0..2].iter().all(|b| b.is_ascii_digit())
            && rb[2] == b':'
            && rb[3..5].iter().all(|b| b.is_ascii_digit())
        {
            let mut pos = 5usize;
            if rb.len() >= pos + 3
                && rb[pos] == b':'
                && rb[pos + 1..pos + 3].iter().all(|b| b.is_ascii_digit())
            {
                pos += 3;
            }
            if rb.len() > pos && rb[pos] == b'.' {
                let mut frac = pos + 1;
                while frac < rb.len() && rb[frac].is_ascii_digit() {
                    frac += 1;
                }
                if frac > pos + 1 {
                    pos = frac;
                }
            }
            if rb.len() > pos && (rb[pos] == b'Z' || rb[pos] == b'z') {
                pos += 1;
            }
            return Some(rest[pos..].trim_start());
        }
    }
    None
}

fn has_secret_token(trimmed: &str) -> bool {
    // Check case-sensitive AWS/Google prefixes at token/assignment boundaries.
    for raw_tok in trimmed.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '=' | ':' | '"' | '\'' | ',' | ';' | '(' | ')' | '[' | ']' | '<' | '>'
            )
    }) {
        if raw_tok.is_empty() {
            continue;
        }
        if (raw_tok.starts_with("AKIA") && raw_tok.len() >= 16)
            || (raw_tok.starts_with("AIza") && raw_tok.len() >= 16)
        {
            return true;
        }
        let lower = raw_tok.to_ascii_lowercase();
        if (lower.starts_with("sk-") && raw_tok.len() >= 12)
            || lower.starts_with("sk_live_")
            || lower.starts_with("rk_live_")
            || lower.starts_with("pk_live_")
            || lower.starts_with("ghp_")
            || lower.starts_with("gho_")
            || lower.starts_with("ghu_")
            || lower.starts_with("ghs_")
            || lower.starts_with("ghr_")
            || lower.starts_with("github_pat_")
            || lower.starts_with("xoxb-")
            || lower.starts_with("xoxp-")
            || lower.starts_with("xoxa-")
            || lower.starts_with("xoxr-")
            || lower.starts_with("xoxs-")
            || lower.starts_with("xapp-")
            // `hf_` alone is too common in ordinary identifiers; only real-length tokens count.
            || (lower.starts_with("hf_") && raw_tok.len() >= 20)
        {
            return true;
        }
    }
    let lower_all = trimmed.to_ascii_lowercase();
    // Every `bearer ` occurrence is judged on its own — an earlier occurrence that sits
    // mid-word (`xbearer`) or carries a too-short value must not mask a real
    // `Bearer <token>` later on the same line, exactly like the credential-assignment
    // and credential-URL checks scan all of their candidates.
    let mut search_from = 0usize;
    while let Some(rel) = lower_all[search_from..].find("bearer ") {
        let idx = search_from + rel;
        search_from = idx + 1;
        let before_ok = idx == 0 || !lower_all.as_bytes()[idx - 1].is_ascii_alphanumeric();
        let after = trimmed[idx + 7..].trim();
        if before_ok && after.len() >= 8 {
            return true;
        }
    }
    false
}

/// Detects PEM private-key blocks such as `-----BEGIN RSA PRIVATE KEY-----`, tolerating OCR that
/// keeps the dashes around a clipped `BEGIN` marker. Certificates (`BEGIN CERTIFICATE`) never match.
fn has_pem_private_key(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    if !lower.contains("private") || !lower.contains("key") {
        return false;
    }
    lower.contains("begin") && lower.contains("---")
}

/// Detects compact JWTs: three non-empty base64url segments whose first starts with `eyJ`
/// (the base64 encoding of `{"`), e.g. `eyJhbGciOi...9.eyJzdWIiOi...fQ.SflKxwRJSMe...`.
fn has_jwt_token(trimmed: &str) -> bool {
    trimmed
        .split(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '=' | ':' | '"' | '\'' | ',' | ';' | '(' | ')' | '[' | ']' | '<' | '>'
                )
        })
        .any(|tok| {
            let parts: Vec<&str> = tok.split('.').collect();
            parts.len() == 3
                && parts[0].starts_with("eyJ")
                && parts.iter().all(|p| {
                    p.len() >= 4
                        && p.chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                })
        })
}

/// Assignment keys whose plaintext values count as on-screen secret leaks.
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

/// Detects plaintext secret assignments like `password=hunter2`, `DB_PASSWORD: "Sup3rS3cret"`,
/// or `api_key = abc12345`. Masked placeholders (`password: ******`) and bare labels
/// (`Enter your password`, no `=`/`:`) never match.
fn has_credential_assignment(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    CREDENTIAL_KEYS.iter().any(|key| {
        let mut search_from = 0usize;
        while let Some(rel) = lower[search_from..].find(key) {
            let at = search_from + rel;
            search_from = at + key.len();
            // The `=`/`:` separator plus a real (non-masked) value keeps this precise: words like
            // `passwordless` or bare labels like `Enter your password` never match.
            if let Some(value) = assignment_value(&lower[at + key.len()..])
                && value.chars().count() >= 4
                && !is_masked_placeholder(value)
            {
                return true;
            }
        }
        false
    })
}

/// Extracts the value of a `= value` / `: value` remainder (leading spaces and quotes stripped).
fn assignment_value(rest: &str) -> Option<&str> {
    let rest = rest.trim_start_matches(' ');
    let (sep_idx, sep) = rest.char_indices().next()?;
    if sep != '=' && sep != ':' {
        return None;
    }
    let after = &rest[sep_idx + sep.len_utf8()..];
    let after = after.trim_start_matches([' ', '"', '\'']);
    Some(after.split_whitespace().next().unwrap_or(""))
}

/// `true` when a credential value is only mask characters (an already-redacted field).
fn is_masked_placeholder(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| matches!(c, '*' | '\u{2022}' | 'x' | 'X' | '.' | '-' | '_'))
}

/// Detects connection strings with embedded credentials, e.g.
/// `postgres://admin:s3cret@db.internal:5432/analytics`. Userinfo without a password
/// (`https://user@site.com`) and `@` symbols after the path never match.
fn has_credential_url(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    let mut search_from = 0usize;
    while let Some(rel) = lower[search_from..].find("://") {
        let rest = &lower[search_from + rel + 3..];
        let authority = rest
            .split(|c: char| c == '/' || c == '?' || c == '#' || c.is_whitespace())
            .next()
            .unwrap_or("");
        if let Some(at_pos) = authority.find('@')
            && authority[..at_pos].contains(':')
        {
            return true;
        }
        search_from += rel + 3;
    }
    false
}

/// Checks whether OCR-recognized screen text contains sensitive PII (email, phone/CCCD/bank digits,
/// API keys/secrets, PEM private-key blocks, JWTs, plaintext password assignments, or
/// credential-bearing connection URLs).
pub fn is_screen_pii_text(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.len() < 5 {
        return false;
    }

    if has_secret_token(trimmed)
        || has_pem_private_key(trimmed)
        || has_jwt_token(trimmed)
        || has_credential_assignment(trimmed)
        || has_credential_url(trimmed)
    {
        return true;
    }

    // Email address pattern: local@domain.tld
    for token in trimmed.split_whitespace() {
        let tok = token.trim_matches(|c: char| {
            matches!(
                c,
                ',' | '.' | ';' | ':' | ')' | '(' | '<' | '>' | '"' | '\''
            )
        });
        if let Some((local, domain)) = tok.split_once('@')
            && !local.is_empty()
            && domain.contains('.')
            && domain.len() >= 4
        {
            return true;
        }
    }

    // Ignore ISO dates / OS clocks / log timestamps (e.g. "2026-11-30 14:22") — but
    // only as a *prefix*: a leading timestamp exempts itself, never the rest of the
    // line, so digits trailing it (a card number beside an OS clock) still flag.
    let digit_scan_text = leading_iso_timestamp(trimmed).unwrap_or(trimmed);

    // Long digit runs (phones, bank accounts, credit cards, Vietnamese 12-digit CCCD),
    // scanned as maximal runs of digits and phone separators ('-', ' ', '.', '+', '(', ')').
    // A run glued into a longer alphanumeric token is a part number, order reference, or
    // similar identifier rather than a number anyone spoke or typed into a form — the exact
    // false-positive stance the spoken-PII flagger's shared written-number finder takes
    // (`SKU9876543210123`, `REF4155550132x`, `x+14155550132`) — so the shield never redacts
    // one, keeping the on-screen classifier in step with the flagger. The check looks at the
    // characters around the number proper (a leading '+' dial prefix counts as part of it):
    // punctuation- or whitespace-delimited numbers still flag, even when hyphens touch them
    // (`order-4155550132-ref`), exactly as the spoken flagger flags them.
    let chars: Vec<char> = digit_scan_text.chars().collect();
    let is_number_char =
        |c: char| c.is_ascii_digit() || matches!(c, '-' | ' ' | '.' | '+' | '(' | ')');
    let mut i = 0usize;
    while i < chars.len() {
        if !is_number_char(chars[i]) {
            i += 1;
            continue;
        }
        let run_start = i;
        while i < chars.len() && is_number_char(chars[i]) {
            i += 1;
        }
        let run = &chars[run_start..i];
        // The number proper starts at its first digit, unless a leading '+' dial prefix
        // is glued to it (then the '+' is part of the match, as in the spoken finder).
        let mut num_start = 0usize;
        if !(run.len() >= 2 && run[0] == '+' && run[1].is_ascii_digit()) {
            while num_start < run.len() && !run[num_start].is_ascii_digit() {
                num_start += 1;
            }
        }
        let mut num_end = run.len();
        while num_end > num_start && !run[num_end - 1].is_ascii_digit() {
            num_end -= 1;
        }
        let digits = run.iter().filter(|c| c.is_ascii_digit()).count();
        let embedded = (run_start + num_start > 0
            && chars[run_start + num_start - 1].is_ascii_alphanumeric())
            || (num_end < run.len() && chars[run_start + num_end].is_ascii_alphanumeric());
        if digits >= 9 && run.len() >= 8 && !embedded {
            return true;
        }
    }

    false
}

// The hard-negative crop ceiling is the published wire contract's privacy bound; like the
// sync-client and the control plane, source it from `tinycut-core-domain` so the number
// cannot drift apart between the layers that enforce it.
use tinycut_core_domain::MAX_HARD_NEGATIVE_CROP_PX;

/// Caps a crop so both edges fit the hard-negative ceiling, returning the target
/// `(width, height)`. A crop already within the ceiling is returned unchanged; a
/// single-pixel floor keeps degenerate crops decodable.
pub fn cap_hard_negative_dims(width: u32, height: u32) -> (u32, u32) {
    let long = width.max(height).max(1);
    if long <= MAX_HARD_NEGATIVE_CROP_PX {
        return (width, height);
    }
    let scale = MAX_HARD_NEGATIVE_CROP_PX as f32 / long as f32;
    (
        (width as f32 * scale).round().max(1.0) as u32,
        (height as f32 * scale).round().max(1.0) as u32,
    )
}

fn crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

fn crc32(bytes: &[u8]) -> u32 {
    let table = crc32_table();
    let mut crc = 0xffff_ffffu32;
    for b in bytes {
        crc = table[((crc ^ *b as u32) & 0xff) as usize] ^ (crc >> 8);
    }
    crc ^ 0xffff_ffff
}

fn adler32(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for byte in bytes {
        a = (a + *byte as u32) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 12);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(kind);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
    out
}

/// Encodes an RGBA8 crop as a valid PNG (8-bit, color type 6, no interlace) using
/// stored (uncompressed) deflate blocks — the tiny, dependency-free encoder for the
/// opt-in vision hard-negative upload, where a decoder on the far side must always
/// recognize the bytes. Pixel rows get the PNG filter byte `0` (none). Returns
/// `None` when the buffer does not describe exactly `width * height` RGBA pixels or
/// either edge is zero.
pub fn encode_png_rgba(rgba: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return None;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if rgba.len() != expected {
        return None;
    }

    // Raw scanlines: one filter byte (`0`, none) + RGBA row.
    let row_len = 1 + (width as usize) * 4;
    let raw_len = row_len.checked_mul(height as usize)?;
    let mut raw = Vec::with_capacity(raw_len);
    for y in 0..height as usize {
        raw.push(0u8);
        let row = &rgba[y * (width as usize) * 4..(y + 1) * (width as usize) * 4];
        raw.extend_from_slice(row);
    }

    // zlib wrapper (stored deflate blocks of at most 65_535 bytes, each introduced
    // by a 5-byte header) around the raw stream plus its Adler-32 trailer.
    let mut deflate =
        Vec::with_capacity(2 + raw_len + ((raw_len / 65_535) + 1) * 5 + 4);
    deflate.push(0x78); // zlib: deflate, 32K window
    deflate.push(0x01); // fastest check bits
    let mut offset = 0usize;
    while offset < raw_len {
        let block_len = (raw_len - offset).min(65_535);
        let last = offset + block_len >= raw_len;
        deflate.push(if last { 0x01 } else { 0x00 }); // BFINAL + BTYPE=00 (stored)
        deflate.extend_from_slice(&(block_len as u16).to_le_bytes());
        deflate.extend_from_slice(&(!(block_len as u16)).to_le_bytes());
        deflate.extend_from_slice(&raw[offset..offset + block_len]);
        offset += block_len;
    }
    deflate.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png =
        Vec::with_capacity(8 + 25 + 12 + deflate.len() + 12 + 12);
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // color type: RGBA
    ihdr.push(0); // deflate
    ihdr.push(0); // filter none
    ihdr.push(0); // no interlace
    png.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
    png.extend_from_slice(&png_chunk(b"IDAT", &deflate));
    png.extend_from_slice(&png_chunk(b"IEND", &[]));
    Some(png)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Walks a PNG's chunks, validating the signature and every CRC.
    fn parse_png(png: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]));
        let mut pos = 8usize;
        let mut chunks = Vec::new();
        while pos + 8 <= png.len() {
            let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
            let kind: [u8; 4] = png[pos + 4..pos + 8].try_into().unwrap();
            let data = png[pos + 8..pos + 8 + len].to_vec();
            let crc = u32::from_be_bytes(
                png[pos + 8 + len..pos + 12 + len].try_into().unwrap(),
            );
            let mut crc_input = Vec::with_capacity(4 + len);
            crc_input.extend_from_slice(&kind);
            crc_input.extend_from_slice(&data);
            assert_eq!(crc, crc32(&crc_input), "chunk {kind:?} CRC mismatch");
            chunks.push((kind, data));
            pos += 12 + len;
        }
        assert_eq!(pos, png.len(), "PNG must end on a chunk boundary");
        chunks
    }

    /// Inflates the stored-deflate IDAT back to its filtered scanline bytes, proving
    /// the zlib framing is well-formed.
    fn inflate_stored_idat(idat: &[u8], expect_raw_len: usize) -> Vec<u8> {
        assert_eq!(&idat[..2], &[0x78, 0x01]);
        let body_end = idat.len() - 4; // trailing Adler-32
        let mut pos = 2usize;
        let mut blocks = Vec::new();
        let mut final_seen = false;
        while !final_seen {
            assert!(pos + 5 <= body_end, "stored block header truncated");
            let header = idat[pos];
            final_seen = header & 0x01 != 0;
            assert_eq!(header & 0x06, 0x00, "block must be a stored block");
            let len = u16::from_le_bytes(idat[pos + 1..pos + 3].try_into().unwrap())
                as usize;
            let nlen = u16::from_le_bytes(idat[pos + 3..pos + 5].try_into().unwrap());
            assert_eq!(len as u16, !nlen, "NLEN must invert LEN");
            assert!(pos + 5 + len <= body_end, "stored block data truncated");
            blocks.extend_from_slice(&idat[pos + 5..pos + 5 + len]);
            pos += 5 + len;
        }
        assert_eq!(pos, body_end, "last stored block must end the stream");
        assert_eq!(blocks.len(), expect_raw_len);
        blocks
    }

    fn stored_block_count(raw_len: usize) -> usize {
        raw_len.div_ceil(65_535).max(1)
    }

    #[test]
    fn encodes_rgba_crop_as_well_framed_png() {
        // 3x2 checkerboard RGBA crop with a distinctive alpha.
        let mut rgba = vec![0u8; 3 * 2 * 4];
        for y in 0..2u32 {
            for x in 0..3u32 {
                let i = ((y * 3 + x) * 4) as usize;
                let on = (x + y) % 2 == 0;
                rgba[i..i + 4].copy_from_slice(&[
                    if on { 255 } else { 10 },
                    if on { 0 } else { 200 },
                    if on { 90 } else { 30 },
                    255,
                ]);
            }
        }
        let png = encode_png_rgba(&rgba, 3, 2).expect("3x2 RGBA crop must encode");
        let chunks = parse_png(&png);
        assert_eq!(chunks[0].0, *b"IHDR");
        assert_eq!(&chunks[0].1[..4], &3u32.to_be_bytes());
        assert_eq!(&chunks[0].1[4..8], &2u32.to_be_bytes());
        assert_eq!(chunks[0].1[8..], [8, 6, 0, 0, 0]);
        assert_eq!(chunks[1].0, *b"IDAT");
        assert_eq!(chunks.last().unwrap().0, *b"IEND");
        assert_eq!(chunks.len(), 3);

        let raw = inflate_stored_idat(&chunks[1].1, 2 * (1 + 3 * 4));
        for y in 0..2usize {
            assert_eq!(raw[y * (1 + 3 * 4)], 0, "filter byte must be none");
            assert_eq!(
                &raw[y * (1 + 3 * 4) + 1..(y + 1) * (1 + 3 * 4)],
                &rgba[y * 3 * 4..(y + 1) * 3 * 4]
            );
        }
    }

    #[test]
    fn stored_blocks_split_at_the_deflate_limit_and_checksum_covers_pixels() {
        // A wide crop pushes the raw stream past one 65_535-byte stored block.
        let width = 16_384u32;
        let height = 1u32;
        let rgba = vec![7u8; (width as usize) * (height as usize) * 4];
        let png = encode_png_rgba(&rgba, width, height).expect("wide crop must encode");
        let chunks = parse_png(&png);
        let idat = &chunks[1].1;
        let raw_len = (height as usize) * (1 + (width as usize) * 4);
        assert_eq!(stored_block_count(raw_len), 2, "test must span two blocks");
        let raw = inflate_stored_idat(idat, raw_len);
        assert!(raw.iter().all(|b| *b == 7 || *b == 0));
        // The Adler-32 trailer must equal the checksum of the raw scanlines.
        let trailer = u32::from_be_bytes(idat[idat.len() - 4..].try_into().unwrap());
        assert_eq!(trailer, adler32(&raw));
    }

    #[test]
    fn rejects_buffers_that_do_not_describe_the_full_crop() {
        assert!(encode_png_rgba(&[], 1, 1).is_none());
        assert!(encode_png_rgba(&[0u8; 3], 1, 1).is_none());
        assert!(encode_png_rgba(&[0u8; 8], 2, 2).is_none());
        assert!(encode_png_rgba(&[], 0, 1).is_none());
        assert!(encode_png_rgba(&[], 1, 0).is_none());
    }

    #[test]
    fn caps_hard_negative_crops_at_the_server_ceiling() {
        // Already inside the ceiling: untouched.
        assert_eq!(cap_hard_negative_dims(120, 60), (120, 60));
        assert_eq!(
            cap_hard_negative_dims(MAX_HARD_NEGATIVE_CROP_PX, MAX_HARD_NEGATIVE_CROP_PX),
            (MAX_HARD_NEGATIVE_CROP_PX, MAX_HARD_NEGATIVE_CROP_PX)
        );
        // 512x128 (the oversized shape the wire contract refuses) scales to 256x64,
        // preserving the 4:1 aspect within rounding.
        assert_eq!(cap_hard_negative_dims(512, 128), (256, 64));
        // A tall sliver keeps both edges inside the ceiling with a pixel floor.
        assert_eq!(cap_hard_negative_dims(1, 1_024), (1, 256));
        assert_eq!(cap_hard_negative_dims(0, 0).0.max(1), 1);
    }
}
