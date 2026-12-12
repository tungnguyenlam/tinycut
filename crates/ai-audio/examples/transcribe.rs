//! Runs the local Whisper + VAD subtitle pipeline on a media file and prints timed lines.
//!
//! ```sh
//! cargo run -p tinycut-ai-audio --example transcribe -- <media> [locale] [start_ms] [end_ms]
//! ```
use std::path::Path;

use tinycut_ai_audio::LocalAudioEngine;
use tinycut_media_engine::{FfmpegMediaExtractor, MediaExtractor};
use tinycut_model_hub::ModelManager;

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .expect("usage: transcribe <media> [locale] [start_ms] [end_ms]");
    let locale = args.next().unwrap_or_else(|| "en-US".into());
    let start_ms: u64 = args.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let end_ms: Option<u64> = args.next().and_then(|v| v.parse().ok());

    let extractor = FfmpegMediaExtractor::default();
    let media = extractor
        .probe_media(Path::new(&path))
        .expect("probe media");
    let pcm = extractor.extract_pcm_16k(&media).expect("extract pcm");
    let lo = ((start_ms * 16) as usize).min(pcm.len());
    let hi = end_ms.map_or(pcm.len(), |e| ((e * 16) as usize).clamp(lo, pcm.len()));

    let mut engine = LocalAudioEngine::from_model_manager(&ModelManager::default());
    engine.locale = locale;
    if std::env::var_os("TINYCUT_PRINT_SILENCES").is_some() {
        for sp in engine.detect_silences(&pcm[lo..hi], 250) {
            println!(
                "silence {:>6} - {:>6}",
                sp.start_ms + start_ms,
                sp.end_ms + start_ms
            );
        }
    }
    let transcript = engine
        .transcribe_pcm_blocking(&pcm[lo..hi], &[])
        .expect("transcribe");
    for seg in &transcript.segments {
        println!(
            "{:>6} - {:>6}  {}",
            seg.start_ms + start_ms,
            seg.end_ms + start_ms,
            seg.text
        );
        for w in &seg.words {
            println!(
                "            {:>6} - {:>6}  {} ({:.2})",
                w.start_ms + start_ms,
                w.end_ms + start_ms,
                w.word,
                w.confidence
            );
        }
    }
}
