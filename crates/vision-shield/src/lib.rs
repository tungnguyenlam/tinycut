mod detectors;
pub mod image_ops;

use std::collections::HashMap;
use std::path::PathBuf;
use tinycut_core_domain::{
    DomainResult, MediaRef, ModelType, NormalizedBox, RedactionKeyframe, RedactionKind,
    RedactionTrack, ShieldConfig,
};
use tinycut_media_engine::{DecodedFrame, FfmpegMediaExtractor};
use tinycut_model_hub::ModelManager;

pub use detectors::detect_qr_codes;

/// The media ref the privacy scan actually decodes: same path and dimensions, but with `fps`
/// replaced by the one frame-clock rule every export path shares
/// ([`FfmpegMediaExtractor::resolve_export_fps`]: ref fps → fresh container probe → the shared
/// fallback).
///
/// The sampled-frame stream counts `frame_index` at the *ref's own* clock
/// (`media.fps / sample_fps` per decoded sample), so passing an unprobed ref (`fps: 0` — a
/// hand-edited workspace JSON, or an audio-only probe result carried into a video flow) made the
/// stream silently fall back to counting *sampled* frames: on a 30 fps source the keyframes
/// landed at 1/5 of the true rate. Every downstream consumer — the CFR burn-in interpolation,
/// the cut-aware redaction XML, the timeline frame→ms conversions — reads keyframes on the
/// export clock, so such a scan redacted at the wrong timeline position: a privacy leak on
/// every clip after the first second.
pub fn resolve_scan_media_ref(extractor: &FfmpegMediaExtractor, media: &MediaRef) -> MediaRef {
    MediaRef {
        fps: extractor.resolve_export_fps(media),
        ..media.clone()
    }
}

/// Raw single-frame detection produced by a local detector (YuNet, RT-DETRv2, PP-OCRv4, or rqrr).
#[derive(Debug, Clone)]
pub struct FrameDetection {
    pub frame_index: u64,
    pub kind: RedactionKind,
    pub bbox: NormalizedBox,
    pub confidence: f32,
    pub embedding: Option<Vec<f32>>,
}

/// Output of a full local Privacy Shield scan: zero-leak padded redaction tracks plus
/// mean identity embeddings keyed by `track_id` (for face tracks when SFace is available).
#[derive(Debug, Clone)]
pub struct PrivacyScanResult {
    pub tracks: Vec<RedactionTrack>,
    pub track_embeddings: HashMap<u64, Vec<f32>>,
}

/// Cosine similarity between two normalized face embeddings (e.g. SFace 128-dim vectors)
/// used for the Creator Face Whitelist.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0_f32;
    let mut na = 0.0_f32;
    let mut nb = 0.0_f32;
    for (x, y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom == 0.0 { 0.0 } else { dot / denom }
}

/// Intersection-over-Union (IoU) between two normalized bounding boxes.
pub fn box_iou(a: NormalizedBox, b: NormalizedBox) -> f32 {
    let ax2 = a.x + a.w;
    let ay2 = a.y + a.h;
    let bx2 = b.x + b.w;
    let by2 = b.y + b.h;

    let ix1 = a.x.max(b.x);
    let iy1 = a.y.max(b.y);
    let ix2 = ax2.min(bx2);
    let iy2 = ay2.min(by2);

    let iw = (ix2 - ix1).max(0.0);
    let ih = (iy2 - iy1).max(0.0);
    let inter = iw * ih;
    let union = (a.w * a.h) + (b.w * b.h) - inter;
    if union <= 0.0 { 0.0 } else { inter / union }
}

/// Applies TinyCut's Zero-Leak Rule to a tracked redaction sequence:
/// expands every bounding box by `cfg.spatial_padding_ratio` (+10% default) and pads
/// `cfg.temporal_padding_frames` (+/-3 frames default) at the start and end of the track.
pub fn apply_zero_leak_padding(
    track: &RedactionTrack,
    cfg: &ShieldConfig,
    total_frames: u64,
) -> RedactionTrack {
    if track.keyframes.is_empty() {
        return track.clone();
    }

    let mut padded: Vec<RedactionKeyframe> = track
        .keyframes
        .iter()
        .map(|kf| RedactionKeyframe {
            frame_index: kf.frame_index,
            bbox: kf.bbox.expand(cfg.spatial_padding_ratio),
            confidence: kf.confidence,
        })
        .collect();

    padded.sort_by_key(|k| k.frame_index);

    let pad = cfg.temporal_padding_frames as u64;
    if pad > 0 {
        let first = padded[0];
        let last = *padded.last().unwrap();
        let mut prefix = Vec::new();
        for offset in (1..=pad).rev() {
            if let Some(frame) = first.frame_index.checked_sub(offset) {
                prefix.push(RedactionKeyframe {
                    frame_index: frame,
                    ..first
                });
            }
        }
        let mut suffix = Vec::new();
        for offset in 1..=pad {
            let frame = last.frame_index.saturating_add(offset);
            if frame < total_frames {
                suffix.push(RedactionKeyframe {
                    frame_index: frame,
                    ..last
                });
            }
        }
        prefix.extend(padded);
        prefix.extend(suffix);
        padded = prefix;
    }

    RedactionTrack {
        keyframes: padded,
        ..track.clone()
    }
}

#[derive(Debug, Clone)]
struct ActiveTrackState {
    track_id: u64,
    kind: RedactionKind,
    last_frame: u64,
    last_bbox: NormalizedBox,
    vx: f32,
    vy: f32,
    keyframes: Vec<RedactionKeyframe>,
    embeddings: Vec<Vec<f32>>,
}

impl ActiveTrackState {
    fn predict_bbox(&self, frame_index: u64) -> NormalizedBox {
        let dt = frame_index.saturating_sub(self.last_frame) as f32;
        let w = if self.last_bbox.w.is_finite() {
            self.last_bbox.w.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let h = if self.last_bbox.h.is_finite() {
            self.last_bbox.h.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let max_x = (1.0 - w).max(0.0);
        let max_y = (1.0 - h).max(0.0);
        let pred_x = self.last_bbox.x + self.vx * dt;
        let pred_y = self.last_bbox.y + self.vy * dt;
        NormalizedBox {
            x: if pred_x.is_finite() {
                pred_x.clamp(0.0, max_x)
            } else {
                0.0
            },
            y: if pred_y.is_finite() {
                pred_y.clamp(0.0, max_y)
            } else {
                0.0
            },
            w,
            h,
        }
    }

    fn update(&mut self, det: &FrameDetection) {
        let dt = det.frame_index.saturating_sub(self.last_frame).max(1) as f32;
        let new_vx = (det.bbox.x - self.last_bbox.x) / dt;
        let new_vy = (det.bbox.y - self.last_bbox.y) / dt;
        self.vx = 0.6 * self.vx + 0.4 * new_vx;
        self.vy = 0.6 * self.vy + 0.4 * new_vy;
        self.last_frame = det.frame_index;
        self.last_bbox = det.bbox;
        self.keyframes.push(RedactionKeyframe {
            frame_index: det.frame_index,
            bbox: det.bbox,
            confidence: det.confidence,
        });
        if let Some(emb) = &det.embedding {
            self.embeddings.push(emb.clone());
        }
    }

    /// Mean identity embedding across every keyframe that carried one.
    fn mean_embedding(&self) -> Option<Vec<f32>> {
        let first = self.embeddings.first()?;
        let dim = first.len();
        let mut sum = vec![0.0_f32; dim];
        let mut count = 0usize;
        for emb in &self.embeddings {
            if emb.len() == dim {
                for (s, v) in sum.iter_mut().zip(emb.iter()) {
                    *s += *v;
                }
                count += 1;
            }
        }
        if count == 0 {
            return None;
        }
        for s in &mut sum {
            *s /= count as f32;
        }
        Some(sum)
    }
}

/// Pure-Rust ByteTrack-style multi-object tracker with two-pass (high/low confidence)
/// IoU association, velocity prediction, and identity-gated face re-identification.
///
/// A track that loses its detections keeps emitting its last confirmed box for every frame it
/// stays alive (`max_lost_frames`), so the keyframe list is contiguous across the whole recovery
/// window and [`interpolate_boxes_for_frame`] never resolves an empty box mid-occlusion.
///
/// When both a track and a candidate detection carry identity embeddings (SFace 128-dim face
/// vectors), a match whose cosine similarity to the track's mean embedding falls below
/// `identity_gate` is refused: a bystander walking into the creator's last-seen spot during a
/// brief occlusion spawns its own track instead of silently re-pointing the creator's track.
/// Without this gate the bystander's embeddings would pollute the track mean, which the
/// Creator Face Whitelist scores — and a polluted mean can leak an unwhitelisted bystander's
/// face unblurred (or wrongly blur the creator's).
///
/// **Fragment rejoin:** a detection that would spawn a new track first tries to rejoin the
/// most recent *retired* track of the same kind (`rejoin_window_frames`, overlapping its held
/// box, identity-compatible). One object the detector lost and found again stays one track —
/// one Shield-lane chip, one blur toggle, one whitelist click — instead of a twin fragment.
#[derive(Debug, Clone)]
pub struct ByteTracker {
    pub high_conf_thresh: f32,
    pub low_conf_thresh: f32,
    pub iou_thresh: f32,
    pub max_lost_frames: u64,
    /// Minimum cosine similarity between a face detection's embedding and the track's mean
    /// embedding for the two to associate. Only enforced when both embeddings exist and have
    /// the same dimension; plates, PII, and QR tracks carry no embeddings and associate by
    /// IoU alone.
    pub identity_gate: f32,
    /// IoU at which a lower-confidence detection is treated as a duplicate of a
    /// higher-confidence detection of the same kind and suppressed before association.
    pub nms_iou_thresh: f32,
    /// Decoded frames after a track's last confirmed detection during which a same-kind,
    /// IoU-overlapping, identity-compatible re-appearance **rejoins** that retired track
    /// instead of spawning a fresh one. An object the detector lost for longer than
    /// `max_lost_frames` but that reappears nearby shortly after is visually still the same
    /// plate or face; without the rejoin the Shield lane grows twin chips for one object and
    /// the Creator Face Whitelist would need one "Keep Unblurred" click per fragment of the
    /// same face. Zero disables the behaviour.
    pub rejoin_window_frames: u64,
    next_id: u64,
    active: Vec<ActiveTrackState>,
    finished: Vec<ActiveTrackState>,
}

impl Default for ByteTracker {
    fn default() -> Self {
        Self {
            high_conf_thresh: 0.50,
            low_conf_thresh: 0.08,
            iou_thresh: 0.25,
            max_lost_frames: 15,
            identity_gate: 0.30,
            nms_iou_thresh: 0.60,
            rejoin_window_frames: 30,
            next_id: 1,
            active: Vec::new(),
            finished: Vec::new(),
        }
    }
}

impl ByteTracker {
    /// `true` when a candidate detection may associate with `track` on identity, not just IoU.
    /// Detections without embeddings (motion-blur recoveries, plates, QR) are always allowed,
    /// so the gate never costs recall where identity information simply is not available.
    fn identity_compatible(&self, track: &ActiveTrackState, det: &FrameDetection) -> bool {
        let Some(det_emb) = det.embedding.as_ref() else {
            return true;
        };
        let Some(track_mean) = track.mean_embedding() else {
            return true;
        };
        if det_emb.is_empty() || det_emb.len() != track_mean.len() {
            return true;
        }
        cosine_similarity(det_emb, &track_mean) >= self.identity_gate
    }

    /// Greedy confidence-ordered NMS within one frame, applied per `RedactionKind`: a
    /// lower-confidence detection whose box overlaps a higher-confidence detection of the
    /// same kind by at least `nms_iou_thresh` is dropped as a duplicate. Detectors (YuNet,
    /// RT-DETRv2, PP-OCRv4) occasionally return two boxes for one object in a single frame;
    /// without this the unmatched twin spawns a second track for the same plate or face —
    /// duplicated Shield-lane chips, double blur, and a redundant "Blur all" target.
    /// Different kinds never suppress each other (a face overlapping a plate stays tracked),
    /// and distinct objects side by side (IoU below the threshold) both survive.
    fn suppress_duplicate_detections(&self, detections: &[FrameDetection]) -> Vec<FrameDetection> {
        if detections.len() < 2 {
            return detections.to_vec();
        }
        let mut order: Vec<usize> = (0..detections.len()).collect();
        order.sort_by(|&a, &b| {
            detections[b]
                .confidence
                .total_cmp(&detections[a].confidence)
        });
        let mut kept = vec![true; detections.len()];
        for (i, &keep_idx) in order.iter().enumerate() {
            if !kept[keep_idx] {
                continue;
            }
            for &other_idx in &order[i + 1..] {
                if kept[other_idx]
                    && detections[keep_idx].kind == detections[other_idx].kind
                    && box_iou(detections[keep_idx].bbox, detections[other_idx].bbox)
                        >= self.nms_iou_thresh
                {
                    kept[other_idx] = false;
                }
            }
        }
        detections
            .iter()
            .enumerate()
            .filter(|(idx, _)| kept[*idx])
            .map(|(_, det)| det.clone())
            .collect()
    }

    /// Locates the most recent retired track a detection can rejoin: same kind, re-appearing
    /// within `rejoin_window_frames` of its last confirmed detection, overlapping its held box
    /// by at least `iou_thresh`, and identity-compatible with it (the same gate that stops a
    /// bystander from hijacking the creator's track also stops a bystander from rejoining it).
    fn find_rejoin_candidate(&self, det: &FrameDetection) -> Option<usize> {
        if self.rejoin_window_frames == 0 {
            return None;
        }
        (0..self.finished.len()).rev().find(|&idx| {
            let track = &self.finished[idx];
            track.kind == det.kind
                && det.frame_index >= track.last_frame
                && det.frame_index.saturating_sub(track.last_frame) <= self.rejoin_window_frames
                && box_iou(track.last_bbox, det.bbox) >= self.iou_thresh
                && self.identity_compatible(track, det)
        })
    }

    pub fn update_frame(&mut self, frame_index: u64, detections: &[FrameDetection]) {
        let detections = self.suppress_duplicate_detections(detections);
        let mut high_dets = Vec::new();
        let mut low_dets = Vec::new();
        for det in detections {
            // Single-class RT-DETRv2 plate scores are calibrated lower (~0.08–0.30) than multi-class detectors.
            let is_high = match det.kind {
                RedactionKind::LicensePlate => det.confidence >= 0.08,
                _ => det.confidence >= self.high_conf_thresh,
            };
            if is_high {
                high_dets.push(det);
            } else if det.confidence >= self.low_conf_thresh {
                low_dets.push(det);
            }
        }

        let mut matched_tracks = vec![false; self.active.len()];
        let mut matched_high = vec![false; high_dets.len()];

        // Pass 1: Associate high-confidence detections with active tracks using highest-IoU-first matching.
        let mut high_pairs: Vec<(usize, usize, f32)> = Vec::new();
        for (d_idx, det) in high_dets.iter().enumerate() {
            for (t_idx, track) in self.active.iter().enumerate() {
                if track.kind != det.kind || !self.identity_compatible(track, det) {
                    continue;
                }
                let iou = box_iou(track.predict_bbox(frame_index), det.bbox);
                if iou >= self.iou_thresh {
                    high_pairs.push((t_idx, d_idx, iou));
                }
            }
        }
        high_pairs.sort_by(|a, b| b.2.total_cmp(&a.2));
        for (t_idx, d_idx, _) in high_pairs {
            if !matched_tracks[t_idx] && !matched_high[d_idx] {
                self.active[t_idx].update(&high_dets[d_idx]);
                matched_tracks[t_idx] = true;
                matched_high[d_idx] = true;
            }
        }

        // Pass 2: Recover unmatched tracks using low-confidence detections (highest-IoU-first).
        let mut matched_low = vec![false; low_dets.len()];
        let mut low_pairs: Vec<(usize, usize, f32)> = Vec::new();
        for (d_idx, det) in low_dets.iter().enumerate() {
            for (t_idx, track) in self.active.iter().enumerate() {
                if matched_tracks[t_idx] || track.kind != det.kind {
                    continue;
                }
                if !self.identity_compatible(track, det) {
                    continue;
                }
                let iou = box_iou(track.predict_bbox(frame_index), det.bbox);
                if iou >= self.iou_thresh {
                    low_pairs.push((t_idx, d_idx, iou));
                }
            }
        }
        low_pairs.sort_by(|a, b| b.2.total_cmp(&a.2));
        for (t_idx, d_idx, _) in low_pairs {
            if !matched_tracks[t_idx] && !matched_low[d_idx] {
                self.active[t_idx].update(&low_dets[d_idx]);
                matched_tracks[t_idx] = true;
                matched_low[d_idx] = true;
            }
        }

        // Spawn new tracks for unmatched high-confidence detections — unless the detection
        // re-identifies a recently retired track (fragment rejoin), in which case the object
        // continues its original track instead of forking a twin.
        for (d_idx, det) in high_dets.iter().enumerate() {
            if !matched_high[d_idx] {
                if let Some(pos) = self.find_rejoin_candidate(det) {
                    let mut track = self.finished.remove(pos);
                    track.update(det);
                    self.active.push(track);
                    continue;
                }
                let id = self.next_id;
                self.next_id += 1;
                self.active.push(ActiveTrackState {
                    track_id: id,
                    kind: det.kind,
                    last_frame: det.frame_index,
                    last_bbox: det.bbox,
                    vx: 0.0,
                    vy: 0.0,
                    keyframes: vec![RedactionKeyframe {
                        frame_index: det.frame_index,
                        bbox: det.bbox,
                        confidence: det.confidence,
                    }],
                    embeddings: det.embedding.iter().cloned().collect(),
                });
            }
        }

        // Retire tracks lost for longer than `max_lost_frames`. On the way out, hold the last
        // confirmed box forward for every frame this tracker still considers the object present:
        // a track only grows a keyframe when a detection lands on it, so without this the whole
        // recovery window resolves to *no* box and the burn-in export writes up to a second of
        // sensitive footage unblurred (and flickers as the mask snaps back on recovery).
        // `last_frame` still records detection history only, so holding boxes forward cannot keep
        // a dead track alive any longer than `max_lost_frames`.
        let mut still_active = Vec::with_capacity(self.active.len());
        for (idx, mut track) in self.active.drain(..).enumerate() {
            let matched = matched_tracks.get(idx).copied().unwrap_or(false);
            if !matched && frame_index > track.last_frame {
                track.keyframes.push(RedactionKeyframe {
                    frame_index,
                    bbox: track.last_bbox,
                    confidence: track.keyframes.last().map_or(0.0, |kf| kf.confidence),
                });
            }
            if frame_index.saturating_sub(track.last_frame) > self.max_lost_frames {
                self.finished.push(track);
            } else {
                still_active.push(track);
            }
        }
        self.active = still_active;
    }

    /// Consumes the tracker and returns all tracks plus mean embeddings per track ID.
    pub fn finish(mut self) -> (Vec<RedactionTrack>, HashMap<u64, Vec<f32>>) {
        self.finished.extend(self.active);
        self.finished.sort_by_key(|t| t.track_id);

        let mut embeddings = HashMap::new();
        let tracks = self
            .finished
            .into_iter()
            .map(|t| {
                if let Some(mean_emb) = t.mean_embedding() {
                    embeddings.insert(t.track_id, mean_emb);
                }
                RedactionTrack {
                    track_id: t.track_id,
                    kind: t.kind,
                    enabled: true,
                    whitelisted: false,
                    keyframes: t.keyframes,
                }
            })
            .collect();
        (tracks, embeddings)
    }
}

/// Marks face tracks matching any whitelisted creator embedding as `whitelisted = true`
/// and `enabled = false` so the creator's own face stays unblurred.
pub fn apply_creator_whitelist(
    tracks: &mut [RedactionTrack],
    track_embeddings: &HashMap<u64, Vec<f32>>,
    whitelisted_embeddings: &[Vec<f32>],
    similarity_threshold: f32,
) {
    if whitelisted_embeddings.is_empty() {
        return;
    }
    for track in tracks.iter_mut() {
        if track.kind != RedactionKind::Face {
            continue;
        }
        if let Some(emb) = track_embeddings.get(&track.track_id)
            && whitelisted_embeddings
                .iter()
                .any(|wl| cosine_similarity(emb, wl) >= similarity_threshold)
        {
            track.whitelisted = true;
            track.enabled = false;
        }
    }
}

/// Linearly interpolates active redaction bounding boxes at an arbitrary `frame_index`
/// (e.g., interpolating 12fps keyframe detections smoothly to 60fps for `wgpu` rendering).
pub fn interpolate_boxes_for_frame(
    tracks: &[RedactionTrack],
    frame_index: u64,
) -> Vec<NormalizedBox> {
    let mut boxes = Vec::new();
    for track in tracks {
        if !track.enabled || track.whitelisted || track.keyframes.is_empty() {
            continue;
        }
        let kfs_owned;
        let kfs: &[RedactionKeyframe] = if track
            .keyframes
            .windows(2)
            .all(|w| w[0].frame_index <= w[1].frame_index)
        {
            &track.keyframes
        } else {
            let mut sorted = track.keyframes.clone();
            sorted.sort_by_key(|k| k.frame_index);
            kfs_owned = sorted;
            &kfs_owned
        };
        if frame_index < kfs[0].frame_index || frame_index > kfs[kfs.len() - 1].frame_index {
            continue;
        }
        match kfs.binary_search_by_key(&frame_index, |k| k.frame_index) {
            Ok(idx) => boxes.push(kfs[idx].bbox),
            Err(next_idx) => {
                if next_idx == 0 || next_idx >= kfs.len() {
                    continue;
                }
                let prev = &kfs[next_idx - 1];
                let next = &kfs[next_idx];
                let span = (next.frame_index - prev.frame_index).max(1) as f32;
                let t = (frame_index - prev.frame_index) as f32 / span;
                boxes.push(NormalizedBox {
                    x: prev.bbox.x + (next.bbox.x - prev.bbox.x) * t,
                    y: prev.bbox.y + (next.bbox.y - prev.bbox.y) * t,
                    w: prev.bbox.w + (next.bbox.w - prev.bbox.w) * t,
                    h: prev.bbox.h + (next.bbox.h - prev.bbox.h) * t,
                });
            }
        }
    }
    boxes
}

/// Local on-device Vision Privacy Shield engine plugged into TinyCut's default lightweight models:
/// - **Faces:** `YuNet 2023mar` ONNX
/// - **Creator Face Re-ID:** `SFace 2021dec` ONNX
/// - **License Plates:** `RT-DETRv2 R18 Plate` ONNX (Apache-2.0)
/// - **Screen PII:** `PP-OCRv4 Mobile Det` + `PP-OCRv3 Mobile En Rec` ONNX + regex PII matcher
/// - **QR Codes:** Built-in pure-Rust `rqrr`
#[derive(Debug, Clone)]
pub struct LocalVisionEngine {
    pub face_detector_onnx: Option<PathBuf>,
    pub face_embedder_onnx: Option<PathBuf>,
    pub plate_detector_onnx: Option<PathBuf>,
    pub screen_ocr_det_onnx: Option<PathBuf>,
    pub screen_ocr_rec_onnx: Option<PathBuf>,
    pub whitelist_threshold: f32,
    pub face_conf_threshold: f32,
    pub plate_conf_threshold: f32,
}

impl Default for LocalVisionEngine {
    fn default() -> Self {
        Self::from_model_manager(&ModelManager::default())
    }
}

impl LocalVisionEngine {
    /// Creates a `LocalVisionEngine` auto-wired to any installed default lightweight models
    /// in `~/.tinycut/models` (or `$TINYCUT_MODELS_DIR`).
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a `LocalVisionEngine` wired to installed models from a specific `ModelManager`.
    pub fn from_model_manager(mgr: &ModelManager) -> Self {
        Self {
            face_detector_onnx: mgr.resolve_if_installed(ModelType::FaceDetector),
            face_embedder_onnx: mgr.resolve_if_installed(ModelType::FaceEmbedder),
            plate_detector_onnx: mgr.resolve_if_installed(ModelType::PlateDetector),
            screen_ocr_det_onnx: mgr.resolve_if_installed(ModelType::ScreenOcrDet),
            screen_ocr_rec_onnx: mgr.resolve_if_installed(ModelType::ScreenOcrRec),
            whitelist_threshold: 0.45,
            face_conf_threshold: 0.60,
            plate_conf_threshold: 0.08,
        }
    }

    /// Runs all enabled local detectors on a single decoded RGBA frame.
    pub fn detect_frame_rgba(
        &self,
        frame: &DecodedFrame,
        cfg: &ShieldConfig,
    ) -> DomainResult<Vec<FrameDetection>> {
        #[cfg(feature = "onnx")]
        {
            let mut bundle = detectors::OnnxDetectorBundle::load(self, cfg)?;
            bundle.detect_frame(frame, cfg)
        }
        #[cfg(not(feature = "onnx"))]
        {
            detectors::detect_frame_non_onnx(frame, cfg)
        }
    }

    /// Extracts an L2-normalized 128-dim SFace identity embedding for a face bounding box
    /// in a single decoded RGBA frame.
    ///
    /// Loads only the SFace ONNX session (without loading YuNet, RT-DETRv2, or OCR).
    /// Returns `Ok(None)` cleanly if the SFace model is not installed or the `onnx` feature is disabled.
    pub fn embed_face_box_in_frame(
        &self,
        frame: &DecodedFrame,
        bbox: NormalizedBox,
    ) -> DomainResult<Option<Vec<f32>>> {
        #[cfg(feature = "onnx")]
        {
            let Some(mut bundle) = detectors::OnnxDetectorBundle::load_sface_only(self)? else {
                return Ok(None);
            };
            let emb = bundle.embed_face_sface(frame, bbox)?;
            Ok(Some(emb))
        }
        #[cfg(not(feature = "onnx"))]
        {
            let _ = (frame, bbox);
            Ok(None)
        }
    }

    /// Runs the full local privacy shield pipeline on `media` with progress reporting,
    /// returning raw (unpadded) tracked keyframes and mean face track embeddings.
    ///
    /// Use this when tracks will be stored in an interactive editor or passed to preview/export
    /// pipelines that apply `ShieldConfig` Zero-Leak padding (`apply_zero_leak_padding`) dynamically.
    pub fn detect_privacy_raw_with_progress<F>(
        &self,
        media: &MediaRef,
        cfg: &ShieldConfig,
        whitelisted_embeddings: &[Vec<f32>],
        mut on_progress: F,
    ) -> DomainResult<PrivacyScanResult>
    where
        F: FnMut(u8, &str),
    {
        let extractor = FfmpegMediaExtractor::default();
        // One clock for the whole scan: every keyframe, the progress total and the tracker
        // patience derive from the shared resolve rule, and the sampled stream decodes a ref
        // stamped with that same resolved rate (see [`resolve_scan_media_ref`]) so its
        // `frame_index` clock matches the export clock every downstream consumer assumes.
        let fps = extractor.resolve_export_fps(media) as f64;
        let total_frames = ((media.duration_ms as f64 / 1000.0) * fps.max(1.0)).round() as u64;
        let total_frames = total_frames.max(1);

        on_progress(5, "Loading detectors");

        let sample_fps = 6.0_f64;
        let frame_step = (fps / sample_fps).max(1.0);
        let lost_patience = fps.round().max((3.0 * frame_step).ceil()).max(15.0) as u64;
        let mut tracker = ByteTracker {
            // Scale lost-frame patience to ~1 second (at least 3 sampled frames) so 60/120fps videos
            // recover across brief occlusions instead of retiring after 1–2 missed samples.
            max_lost_frames: lost_patience,
            // A detector drop-out longer than the recovery window still usually means one
            // object, so the rejoin window scales with the same ~1 second of decoded frames.
            rejoin_window_frames: lost_patience,
            ..ByteTracker::default()
        };
        let path = PathBuf::from(&media.path);
        let mut last_pct: u8 = 10;

        if path.exists() && media.width > 0 && media.height > 0 {
            let max_width = if cfg.detect_screen_pii { 1280 } else { 640 };
            // Decode through a ref stamped with the resolved export clock, never the raw
            // ref: the sampled stream's frame_index arithmetic follows the ref's fps.
            let scan_media = resolve_scan_media_ref(&extractor, media);
            let frame_stream = extractor.stream_sampled_frames_rgba(&scan_media, 6.0, max_width)?;

            #[cfg(feature = "onnx")]
            {
                let mut bundle = detectors::OnnxDetectorBundle::load(self, cfg)?;
                for frame_res in frame_stream {
                    let frame = frame_res?;
                    let dets = bundle.detect_frame(&frame, cfg)?;
                    tracker.update_frame(frame.frame_index, &dets);
                    let ratio = (frame.frame_index as f64 / total_frames as f64).clamp(0.0, 1.0);
                    let pct = ((10.0 + ratio * 80.0).round() as u8)
                        .clamp(10, 90)
                        .max(last_pct);
                    last_pct = pct;
                    on_progress(pct, "Scanning video frames");
                }
            }

            #[cfg(not(feature = "onnx"))]
            for frame_res in frame_stream {
                let frame = frame_res?;
                let dets = detectors::detect_frame_non_onnx(&frame, cfg)?;
                tracker.update_frame(frame.frame_index, &dets);
                let ratio = (frame.frame_index as f64 / total_frames as f64).clamp(0.0, 1.0);
                let pct = ((10.0 + ratio * 80.0).round() as u8)
                    .clamp(10, 90)
                    .max(last_pct);
                last_pct = pct;
                on_progress(pct, "Scanning video frames");
            }
        } else {
            // Deterministic preview tracks when no video file is on disk (e.g., UI sandbox).
            let sample_frames = [0_u64, 15, 30, 45];
            for (idx, &f) in sample_frames.iter().enumerate() {
                let mut dets = Vec::new();
                if cfg.detect_plates {
                    dets.push(FrameDetection {
                        frame_index: f,
                        kind: RedactionKind::LicensePlate,
                        bbox: NormalizedBox {
                            x: 0.35 + (idx as f32) * 0.02,
                            y: 0.68,
                            w: 0.16,
                            h: 0.08,
                        },
                        confidence: 0.92,
                        embedding: None,
                    });
                }
                if cfg.detect_faces {
                    dets.push(FrameDetection {
                        frame_index: f,
                        kind: RedactionKind::Face,
                        bbox: NormalizedBox {
                            x: 0.12 + (idx as f32) * 0.01,
                            y: 0.18,
                            w: 0.12,
                            h: 0.18,
                        },
                        confidence: 0.89,
                        embedding: Some(vec![0.6, 0.8]),
                    });
                    dets.push(FrameDetection {
                        frame_index: f,
                        kind: RedactionKind::Face,
                        bbox: NormalizedBox {
                            x: 0.72,
                            y: 0.22,
                            w: 0.10,
                            h: 0.15,
                        },
                        confidence: 0.85,
                        embedding: Some(vec![-0.8, 0.6]),
                    });
                }
                tracker.update_frame(f, &dets);
                let ratio = (f as f64 / total_frames as f64).clamp(0.0, 1.0);
                let pct = ((10.0 + ratio * 80.0).round() as u8)
                    .clamp(10, 90)
                    .max(last_pct);
                last_pct = pct;
                on_progress(pct, "Scanning video frames");
            }
        }

        on_progress(95, "Applying creator face whitelist");

        let (mut tracks, embeddings) = tracker.finish();
        apply_creator_whitelist(
            &mut tracks,
            &embeddings,
            whitelisted_embeddings,
            self.whitelist_threshold.clamp(0.0, 1.0),
        );

        on_progress(100, "Done");

        Ok(PrivacyScanResult {
            tracks,
            track_embeddings: embeddings,
        })
    }

    /// Runs the full local privacy shield pipeline on `media` with progress reporting,
    /// returning both zero-leak padded tracks and mean face track embeddings:
    /// 1. Samples keyframes via `FfmpegMediaExtractor` when `media.path` exists.
    /// 2. Loads configured ONNX sessions once (`YuNet`, `SFace`, `RT-DETRv2`, `PP-OCRv4/v3`) and
    ///    runs them plus built-in `rqrr` QR detection on every sampled frame.
    /// 3. Tracks detections across frames with `ByteTracker`.
    /// 4. Filters out whitelisted creator faces (`apply_creator_whitelist`).
    /// 5. Applies Zero-Leak spatial (+10%) & temporal (±3 frames) padding.
    pub fn detect_privacy_local_with_progress<F>(
        &self,
        media: &MediaRef,
        cfg: &ShieldConfig,
        whitelisted_embeddings: &[Vec<f32>],
        mut on_progress: F,
    ) -> DomainResult<PrivacyScanResult>
    where
        F: FnMut(u8, &str),
    {
        // The zero-leak temporal clamp must count on the same clock the raw scan stamped its
        // keyframes with (see [`detect_privacy_raw_with_progress`]): an unprobed ref resolved
        // to a probed 25 fps rate would otherwise be clamped against a phantom 1-fps clock.
        let fps = FfmpegMediaExtractor::default().resolve_export_fps(media);
        let total_frames = ((media.duration_ms as f64 / 1000.0) * fps.max(1.0) as f64).round() as u64;
        let total_frames = total_frames.max(1);

        let mut scan = self.detect_privacy_raw_with_progress(
            media,
            cfg,
            whitelisted_embeddings,
            |pct, msg| {
                if pct < 100 {
                    on_progress(pct, msg);
                }
            },
        )?;

        on_progress(98, "Applying zero-leak padding");
        scan.tracks = scan
            .tracks
            .iter()
            .map(|t| apply_zero_leak_padding(t, cfg, total_frames))
            .collect();
        on_progress(100, "Done");

        Ok(scan)
    }

    /// Runs the full local privacy shield pipeline on `media` and returns the padded tracks.
    pub fn detect_privacy_local(
        &self,
        media: &MediaRef,
        cfg: &ShieldConfig,
        whitelisted_embeddings: &[Vec<f32>],
    ) -> DomainResult<Vec<RedactionTrack>> {
        let res =
            self.detect_privacy_local_with_progress(media, cfg, whitelisted_embeddings, |_, _| {})?;
        Ok(res.tracks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creator_whitelist_cosine_similarity() {
        let creator = [0.6_f32, 0.8];
        let same = [0.6_f32, 0.8];
        let bystander = [-0.8_f32, 0.6];
        assert!(cosine_similarity(&creator, &same) > 0.99);
        assert!(cosine_similarity(&creator, &bystander).abs() < 0.01);
    }

    #[test]
    fn zero_leak_padding_adds_temporal_and_spatial_margins() {
        let track = RedactionTrack {
            track_id: 1,
            kind: RedactionKind::LicensePlate,
            enabled: true,
            whitelisted: false,
            keyframes: vec![RedactionKeyframe {
                frame_index: 10,
                bbox: NormalizedBox {
                    x: 0.4,
                    y: 0.5,
                    w: 0.2,
                    h: 0.1,
                },
                confidence: 0.92,
            }],
        };
        let padded = apply_zero_leak_padding(&track, &ShieldConfig::default(), 100);
        assert_eq!(padded.keyframes.len(), 7);
        assert_eq!(padded.keyframes.first().unwrap().frame_index, 7);
        assert_eq!(padded.keyframes.last().unwrap().frame_index, 13);
        assert!(padded.keyframes[3].bbox.w > 0.2);
    }

    #[test]
    fn bytetracker_tracks_objects_and_recovers_low_conf_frames() {
        let mut tracker = ByteTracker::default();
        tracker.update_frame(
            0,
            &[FrameDetection {
                frame_index: 0,
                kind: RedactionKind::Face,
                bbox: NormalizedBox {
                    x: 0.20,
                    y: 0.50,
                    w: 0.15,
                    h: 0.08,
                },
                confidence: 0.90,
                embedding: None,
            }],
        );
        // Motion-blurred frame with low confidence (0.25) should still stay on track_id 1
        tracker.update_frame(
            2,
            &[FrameDetection {
                frame_index: 2,
                kind: RedactionKind::Face,
                bbox: NormalizedBox {
                    x: 0.22,
                    y: 0.50,
                    w: 0.15,
                    h: 0.08,
                },
                confidence: 0.25,
                embedding: None,
            }],
        );
        let (tracks, _) = tracker.finish();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].keyframes.len(), 2);
    }

    fn face_det(frame: u64, x: f32, conf: f32) -> FrameDetection {
        FrameDetection {
            frame_index: frame,
            kind: RedactionKind::Face,
            bbox: NormalizedBox {
                x,
                y: 0.50,
                w: 0.15,
                h: 0.08,
            },
            confidence: conf,
            embedding: None,
        }
    }

    #[test]
    fn bytetracker_nms_collapses_duplicate_detections_into_one_track() {
        let mut tracker = ByteTracker::default();
        // YuNet-style duplicate: two boxes over the same face in one frame (IoU ~1.0).
        tracker.update_frame(0, &[face_det(0, 0.20, 0.93), face_det(0, 0.205, 0.71)]);
        tracker.update_frame(2, &[face_det(2, 0.22, 0.88)]);
        let (tracks, _) = tracker.finish();
        assert_eq!(
            tracks.len(),
            1,
            "the duplicate twin must not spawn a second track"
        );
        // The surviving track follows the higher-confidence box (IoU with it stays above the
        // association threshold, so no second track is born on the next frame either).
        assert_eq!(tracks[0].keyframes.len(), 2);
    }

    #[test]
    fn bytetracker_nms_keeps_distinct_nearby_objects() {
        let mut tracker = ByteTracker::default();
        // Two faces side by side (IoU 0) must both be tracked.
        tracker.update_frame(0, &[face_det(0, 0.10, 0.90), face_det(0, 0.60, 0.85)]);
        let (tracks, _) = tracker.finish();
        assert_eq!(tracks.len(), 2);
    }

    #[test]
    fn bytetracker_nms_never_suppresses_across_kinds() {
        let mut tracker = ByteTracker::default();
        // A plate detected inside a face's box is a different object class: both survive.
        tracker.update_frame(
            0,
            &[
                face_det(0, 0.30, 0.90),
                FrameDetection {
                    frame_index: 0,
                    kind: RedactionKind::LicensePlate,
                    bbox: NormalizedBox {
                        x: 0.30,
                        y: 0.50,
                        w: 0.15,
                        h: 0.08,
                    },
                    confidence: 0.60,
                    embedding: None,
                },
            ],
        );
        let (tracks, _) = tracker.finish();
        assert_eq!(tracks.len(), 2);
        assert!(tracks.iter().any(|t| t.kind == RedactionKind::Face));
        assert!(tracks.iter().any(|t| t.kind == RedactionKind::LicensePlate));
    }

    #[test]
    fn bytetracker_nms_low_confidence_twin_does_not_steal_from_high_confidence() {
        let mut tracker = ByteTracker::default();
        // Duplicate pair where the weaker box arrives first: suppression is confidence-ordered,
        // so the stronger detection still wins the track even when it is not first in the batch.
        tracker.update_frame(0, &[face_det(0, 0.20, 0.30), face_det(0, 0.202, 0.95)]);
        let (tracks, _) = tracker.finish();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].keyframes[0].confidence, 0.95);
    }

    #[test]
    fn whitelist_disables_creator_face_and_keeps_bystander_blurred() {
        let engine = LocalVisionEngine::new();
        let media = MediaRef {
            id: uuid::Uuid::new_v4(),
            path: "/nonexistent/preview.mp4".into(),
            duration_ms: 3_000,
            width: 1920,
            height: 1080,
            fps: 30.0,
        };
        let tracks = engine
            .detect_privacy_local(&media, &ShieldConfig::default(), &[vec![0.6, 0.8]])
            .unwrap();

        let whitelisted_faces: Vec<_> = tracks.iter().filter(|t| t.whitelisted).collect();
        let active_faces: Vec<_> = tracks
            .iter()
            .filter(|t| t.kind == RedactionKind::Face && t.enabled)
            .collect();
        assert_eq!(whitelisted_faces.len(), 1);
        assert_eq!(active_faces.len(), 1);

        let mid_boxes = interpolate_boxes_for_frame(&tracks, 22);
        assert_eq!(mid_boxes.len(), 2);
    }

    #[test]
    fn detect_privacy_local_with_progress_reports_monotonic_progress_and_embeddings() {
        let engine = LocalVisionEngine::new();
        let media = MediaRef {
            id: uuid::Uuid::new_v4(),
            path: "/nonexistent/preview.mp4".into(),
            duration_ms: 3_000,
            width: 1920,
            height: 1080,
            fps: 30.0,
        };

        let mut progress_events: Vec<(u8, String)> = Vec::new();
        let scan = engine
            .detect_privacy_local_with_progress(
                &media,
                &ShieldConfig::default(),
                &[vec![0.6, 0.8]],
                |pct, msg| progress_events.push((pct, msg.to_string())),
            )
            .unwrap();

        assert!(progress_events.len() >= 4);
        assert_eq!(progress_events.first().unwrap().0, 5);
        assert_eq!(progress_events.last().unwrap().0, 100);
        for window in progress_events.windows(2) {
            assert!(
                window[1].0 >= window[0].0,
                "progress must be monotonic: {} -> {}",
                window[0].0,
                window[1].0
            );
        }

        // Every face track must have a corresponding embedding in track_embeddings.
        let face_tracks: Vec<_> = scan
            .tracks
            .iter()
            .filter(|t| t.kind == RedactionKind::Face)
            .collect();
        assert_eq!(face_tracks.len(), 2);
        for face in &face_tracks {
            let emb = scan
                .track_embeddings
                .get(&face.track_id)
                .expect("face track must have embedding");
            assert_eq!(emb.len(), 2);
        }

        // Whitelist matching should disable the matching creator face while keeping the bystander enabled.
        let whitelisted: Vec<_> = face_tracks.iter().filter(|t| t.whitelisted).collect();
        let active: Vec<_> = face_tracks.iter().filter(|t| t.enabled).collect();
        assert_eq!(whitelisted.len(), 1);
        assert_eq!(active.len(), 1);
        let creator_emb = &scan.track_embeddings[&whitelisted[0].track_id];
        assert!(cosine_similarity(creator_emb, &[0.6, 0.8]) > 0.99);
    }

    #[test]
    fn detect_privacy_raw_returns_unpadded_tracks_preventing_double_padding() {
        let engine = LocalVisionEngine::new();
        let media = MediaRef {
            id: uuid::Uuid::new_v4(),
            path: "/nonexistent/preview.mp4".into(),
            duration_ms: 3_000,
            width: 1920,
            height: 1080,
            fps: 30.0,
        };
        let cfg = ShieldConfig {
            spatial_padding_ratio: 0.15,
            temporal_padding_frames: 4,
            ..ShieldConfig::default()
        };

        let raw = engine
            .detect_privacy_raw_with_progress(&media, &cfg, &[], |_, _| {})
            .unwrap();
        let plate_raw = raw
            .tracks
            .iter()
            .find(|t| t.kind == RedactionKind::LicensePlate)
            .expect("plate track");
        assert_eq!(plate_raw.keyframes.len(), 4);
        assert_eq!(plate_raw.keyframes.first().unwrap().frame_index, 0);
        assert_eq!(plate_raw.keyframes.last().unwrap().frame_index, 45);
        assert!((plate_raw.keyframes[0].bbox.w - 0.16).abs() < 1e-5);

        // Applying Zero-Leak padding once matches detect_privacy_local_with_progress.
        let padded_once = apply_zero_leak_padding(plate_raw, &cfg, 90);
        assert_eq!(padded_once.keyframes.last().unwrap().frame_index, 49);
        assert!((padded_once.keyframes[0].bbox.w - 0.16 * 1.15).abs() < 1e-4);
    }

    #[test]
    fn embed_face_box_in_frame_returns_none_when_model_unset_or_missing() {
        let frame = DecodedFrame {
            frame_index: 0,
            width: 64,
            height: 64,
            rgba: vec![128u8; 64 * 64 * 4],
        };
        let bbox = NormalizedBox {
            x: 0.25,
            y: 0.25,
            w: 0.5,
            h: 0.5,
        };

        let mut engine = LocalVisionEngine::new();
        engine.face_embedder_onnx = None;
        assert_eq!(engine.embed_face_box_in_frame(&frame, bbox).unwrap(), None);

        engine.face_embedder_onnx = Some(PathBuf::from("/nonexistent/sface_model.onnx"));
        assert_eq!(engine.embed_face_box_in_frame(&frame, bbox).unwrap(), None);
    }

    #[test]
    fn screen_pii_classifier_flags_emails_phones_and_keys() {
        assert!(image_ops::is_screen_pii_text("contact: alice@tinycut.dev"));
        assert!(image_ops::is_screen_pii_text("0912 345 678"));
        assert!(image_ops::is_screen_pii_text(
            "OPENAI_API_KEY=sk-1234567890abcdef"
        ));
        assert!(image_ops::is_screen_pii_text("AKIAIOSFODNN7EXAMPLE"));
        assert!(!image_ops::is_screen_pii_text("Hello Saigon Vlog"));
        // Normal hyphenated UI words and ISO timestamps must not false-positive as secrets/phones.
        assert!(!image_ops::is_screen_pii_text("task-list"));
        assert!(!image_ops::is_screen_pii_text("disk-0 desk-setup mask-id"));
        assert!(!image_ops::is_screen_pii_text("2026-11-30 14:22"));
        assert!(!image_ops::is_screen_pii_text("2026-11-30 14:22:09"));
    }

    #[test]
    fn screen_pii_hf_floor_is_twenty_characters() {
        // The `hf_` length floor is a parity surface shared with the on-device
        // scrubber (`scrub_pii`) and the spoken-PII detector. The classifier must
        // count an `hf_` token only at 20+ characters (17+ after the prefix), so a
        // 19-character identifier like `hf_model_checkpoint` shown on screen is not
        // flagged as a secret while a real-length HF token is.
        let below = format!("hf_{}", "a".repeat(16)); // 19 total — one short
        let at_floor = format!("hf_{}", "a".repeat(17)); // 20 total — the floor
        assert_eq!(below.len(), 19);
        assert_eq!(at_floor.len(), 20);
        assert!(
            !image_ops::is_screen_pii_text(&below),
            "19-char hf_ must not flag"
        );
        assert!(
            image_ops::is_screen_pii_text(&at_floor),
            "20-char hf_ must flag"
        );
        // A realistic identifier at the same length stays unflagged.
        assert!(!image_ops::is_screen_pii_text("hf_model_checkpoint"));
    }

    #[test]
    fn screen_pii_timestamp_exemption_covers_only_the_timestamp_prefix() {
        // A leading OS clock / log timestamp exempts *itself* — never the whole line.
        // The exemption used to skip the digit-run scan for the entire string, so a
        // card number or CCCD displayed beside a timestamp escaped detection.
        assert!(!image_ops::is_screen_pii_text("2026-11-30 14:22"));
        assert!(!image_ops::is_screen_pii_text("2026-11-30 14:22:09"));
        assert!(!image_ops::is_screen_pii_text("2026-11-30T14:22:09.123Z"));
        assert!(!image_ops::is_screen_pii_text("2026-11-30 14:22:09 +0700"));
        assert!(!image_ops::is_screen_pii_text(
            "2026/11/30 14:22 order shipped"
        ));
        assert!(image_ops::is_screen_pii_text(
            "2026-11-30 14:22 4111111111111111"
        ));
        assert!(image_ops::is_screen_pii_text(
            "2026-11-30 14:22:09 012345678901"
        ));
        assert!(image_ops::is_screen_pii_text(
            "2026/11/30 14:22 order 4155550132"
        ));
        // The date itself without a time component keeps the old whole-string
        // behaviour: its digits are only exempt when nothing sensitive trails them.
        assert!(!image_ops::is_screen_pii_text("2026-11-30"));
    }

    #[test]
    fn screen_pii_never_flags_a_number_embedded_in_a_longer_alphanumeric_token() {
        // The on-screen mirror of the spoken-PII flagger's rule: a digit run glued into a
        // longer alphanumeric token is a part number, order reference, or SKU — not a number
        // anyone spoke — so a dashboard of order references never gets redacted as PII.
        assert!(!image_ops::is_screen_pii_text("SKU9876543210123"));
        assert!(!image_ops::is_screen_pii_text("REF4155550132x"));
        assert!(!image_ops::is_screen_pii_text("x+14155550132"));
        // Whitespace- or punctuation-delimited numbers still flag, even when hyphens touch
        // them — the same stance the spoken finder takes (its matches end at a digit, so
        // adjacent hyphens are "just punctuation", which is why `SKU-9876543210123` flags
        // on both sides while `SKU9876543210123` never does).
        assert!(image_ops::is_screen_pii_text(
            "order SKU-9876543210123 shipped"
        ));
        assert!(image_ops::is_screen_pii_text("order-4155550132-ref"));
        assert!(image_ops::is_screen_pii_text("call 4155550132 now"));
        assert!(image_ops::is_screen_pii_text("call (415) 555-0132."));
        assert!(image_ops::is_screen_pii_text("dial +1-415-555-0132"));
    }

    #[test]
    fn screen_pii_classifier_flags_modern_provider_tokens() {
        // Stripe secret/restricted keys (the publishable `pk_live_` was already covered — the
        // *secret* half of the pair must not slip through), GitHub fine-grained & app tokens,
        // Slack non-bot tokens, and real-length Hugging Face tokens.
        assert!(image_ops::is_screen_pii_text(
            "sk_live_FIXTURE-not-a-real-key"
        ));
        assert!(image_ops::is_screen_pii_text("rk_live_Mrk9xQ2bB7"));
        assert!(image_ops::is_screen_pii_text(
            "github_pat_11ABCDEFG0someLongToken"
        ));
        assert!(image_ops::is_screen_pii_text(
            "ghs_16C7e42F292c6912E7610c2f294c"
        ));
        assert!(image_ops::is_screen_pii_text("xoxp-user-token-here"));
        assert!(image_ops::is_screen_pii_text("xapp-1-A0SBHSD"));
        assert!(image_ops::is_screen_pii_text(
            "hf_qwRTyuiOPasdfGHjklZXcvbnnm1234567890"
        ));
        // Words that merely resemble a prefix — and the xoxo emoji — stay clean.
        assert!(!image_ops::is_screen_pii_text("xoxo friends"));
        assert!(!image_ops::is_screen_pii_text(
            "github pages and github actions"
        ));
        assert!(!image_ops::is_screen_pii_text(
            "set hf_model_path before training"
        ));
    }

    #[test]
    fn screen_pii_bearer_check_judges_every_occurrence_not_just_the_first() {
        // A Bearer credential later on the same OCR line must still flag even when an
        // earlier `bearer ` occurrence is mid-word (so its boundary check fails) or
        // carries a value too short to be a token: the first-occurrence-only scan used
        // to give up at the first candidate and leak the real token into the frame.
        assert!(image_ops::is_screen_pii_text("bearer abcdefgh12345"));
        assert!(image_ops::is_screen_pii_text(
            "xbearer short1 bearer abcdefgh12345"
        ));
        assert!(image_ops::is_screen_pii_text(
            "bearer short. Bearer abcdefgh12345"
        ));
        assert!(image_ops::is_screen_pii_text(
            "auth: none - Bearer zX9#kQ2vT4pL"
        ));
        // Prose and mid-word fragments alone still never flag.
        assert!(!image_ops::is_screen_pii_text("xbearer token"));
        assert!(!image_ops::is_screen_pii_text("bearer short"));
    }

    #[test]
    fn screen_pii_classifier_flags_pem_keys_jwts_passwords_and_credential_urls() {
        // PEM private-key blocks (standard and lowercased OCR output).
        assert!(image_ops::is_screen_pii_text(
            "-----BEGIN RSA PRIVATE KEY-----"
        ));
        assert!(image_ops::is_screen_pii_text(
            "-----BEGIN OPENSSH PRIVATE KEY-----"
        ));
        assert!(image_ops::is_screen_pii_text(
            "---- begin encrypted private key ----"
        ));
        // Certificates and prose mentioning keys must not false-positive.
        assert!(!image_ops::is_screen_pii_text(
            "-----BEGIN CERTIFICATE-----"
        ));
        assert!(!image_ops::is_screen_pii_text(
            "Press the secret button to begin"
        ));
        // Compact JWTs (header.payload.signature, base64url).
        assert!(image_ops::is_screen_pii_text(
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c"
        ));
        assert!(image_ops::is_screen_pii_text(
            "token: eyJhbGciOiJIUzI1NiJ9.eyJhIjoxfQ.abcd1234"
        ));
        // Version strings and dotted domains are not JWTs.
        assert!(!image_ops::is_screen_pii_text(
            "release v1.2.3 shipped today"
        ));
        assert!(!image_ops::is_screen_pii_text("www.example.com is down"));
        // Plaintext credential assignments (various keys, separators, and quoting styles).
        assert!(image_ops::is_screen_pii_text("password=hunter2secret"));
        assert!(image_ops::is_screen_pii_text("db_password: 'Sup3rS3cret'"));
        assert!(image_ops::is_screen_pii_text("MY_APP_SECRET =  xK9#mQ2vT4"));
        assert!(image_ops::is_screen_pii_text("refresh_token=abc12345def"));
        // Masked password fields and bare labels must not false-positive.
        assert!(!image_ops::is_screen_pii_text("password: ********"));
        assert!(!image_ops::is_screen_pii_text("Enter your password"));
        assert!(!image_ops::is_screen_pii_text(
            "max_token_count: 4096 items"
        ));
        // Connection strings with embedded credentials.
        assert!(image_ops::is_screen_pii_text(
            "postgres://admin:s3cret@db.internal:5432/analytics"
        ));
        assert!(image_ops::is_screen_pii_text(
            "mongodb+srv://app:P4ssw0rd@cluster0.abcde.mongodb.net/mydb"
        ));
        assert!(image_ops::is_screen_pii_text(
            "mysql://root:pw@localhost:3306/prod"
        ));
        // Plain URLs and paths containing '@' (after the authority) never match as credential URLs.
        assert!(!image_ops::is_screen_pii_text(
            "https://example.com/pricing@features"
        ));
        assert!(!image_ops::is_screen_pii_text(
            "https://tinycut.dev/dashboard"
        ));
    }

    #[test]
    fn bytetracker_holds_last_confirmed_box_through_the_lost_window_so_no_frame_leaks() {
        // Mirrors the real 30 fps pipeline: the vision pass samples 6 fps, so `update_frame`
        // only sees decoded frames 0, 5, 10, …, while the burn-in export asks for *every*
        // decoded frame. `max_lost_frames` is scaled to ~1 s of decoded frames.
        let mut tracker = ByteTracker {
            max_lost_frames: 30,
            ..ByteTracker::default()
        };
        let plate = |f: u64| FrameDetection {
            frame_index: f,
            kind: RedactionKind::LicensePlate,
            bbox: NormalizedBox {
                x: 0.30,
                y: 0.60,
                w: 0.16,
                h: 0.08,
            },
            confidence: 0.9,
            embedding: None,
        };

        // A plate is tracked on sampled frames 0…100, then the detector drops it for ~1 s
        // (a passing truck, motion blur, a face turned away).
        for f in (0..=100_u64).step_by(5) {
            tracker.update_frame(f, &[plate(f)]);
        }
        for f in (105..=130_u64).step_by(5) {
            tracker.update_frame(f, &[]);
        }
        // Frame 135 exhausts the tracker's patience and retires the track here.
        tracker.update_frame(135, &[]);

        let (tracks, _) = tracker.finish();
        assert_eq!(tracks.len(), 1);

        // Every decoded frame the tracker still considered the plate present must resolve to a
        // redaction box. An empty box list makes the export write that frame unblurred.
        for f in 100..=135_u64 {
            let boxes = interpolate_boxes_for_frame(&tracks, f);
            assert_eq!(
                boxes.len(),
                1,
                "frame {f} would export with the plate unblurred"
            );
            assert_eq!(boxes[0], tracks[0].keyframes.last().unwrap().bbox);
        }

        // Past retirement the track is genuinely gone, so nothing is over-redacted.
        assert!(interpolate_boxes_for_frame(&tracks, 136).is_empty());

        // The burn-in export consumes the zero-leak *padded* track, so re-check the same
        // window through that path (+10% spatial margin, ±3 frame temporal padding).
        let cfg = ShieldConfig::default();
        let padded = apply_zero_leak_padding(&tracks[0], &cfg, 200);
        for f in 100..=135_u64 {
            assert_eq!(
                interpolate_boxes_for_frame(std::slice::from_ref(&padded), f).len(),
                1,
                "padded track leaks frame {f}"
            );
        }
    }

    #[test]
    fn bytetracker_identity_gate_stops_a_bystander_from_hijacking_the_creators_track() {
        // The Creator Face Whitelist scores each track's MEAN embedding. Without an identity
        // gate, a bystander who steps into the creator's held box during a brief occlusion
        // re-matches to the creator's track and pollutes that mean — polluting it enough to
        // whitelist (i.e. leave unblurred) a face that is not the creator.
        let mut tracker = ByteTracker::default();
        let face = |f: u64, x: f32, emb: Vec<f32>| FrameDetection {
            frame_index: f,
            kind: RedactionKind::Face,
            bbox: NormalizedBox {
                x,
                y: 0.20,
                w: 0.10,
                h: 0.15,
            },
            confidence: 0.9,
            embedding: Some(emb),
        };

        // Frame 0: the creator (embedding [0.6, 0.8]) is detected.
        tracker.update_frame(0, &[face(0, 0.40, vec![0.6, 0.8])]);
        // Frame 5: brief occlusion (a passing shoulder) — the track holds its box alive.
        tracker.update_frame(5, &[]);
        // Frame 10: a BYSTANDER (embedding [-0.8, 0.6]) stands exactly where the held box is.
        tracker.update_frame(10, &[face(10, 0.40, vec![-0.8, 0.6])]);

        let (tracks, embs) = tracker.finish();
        assert_eq!(
            tracks.len(),
            2,
            "the bystander must spawn its own track, not re-point the creator's"
        );

        // The creator track keeps a clean identity: its mean stays the creator's embedding.
        let creator = tracks.iter().find(|t| t.track_id == 1).unwrap();
        let creator_emb = &embs[&creator.track_id];
        assert!(cosine_similarity(creator_emb, &[0.6, 0.8]) > 0.99);
        // The bystander track carries the bystander's identity.
        let bystander = tracks.iter().find(|t| t.track_id == 2).unwrap();
        let bystander_emb = &embs[&bystander.track_id];
        assert!(cosine_similarity(bystander_emb, &[-0.8, 0.6]) > 0.99);

        // End-to-end: the Creator Face Whitelist disables exactly the creator track, and the
        // bystander remains blurred. Without the gate the polluted mean whitelists BOTH.
        let mut tracks = tracks;
        apply_creator_whitelist(&mut tracks, &embs, &[vec![0.6, 0.8]], 0.45);
        let whitelisted: Vec<_> = tracks.iter().filter(|t| t.whitelisted).collect();
        let active: Vec<_> = tracks
            .iter()
            .filter(|t| t.enabled && !t.whitelisted)
            .collect();
        assert_eq!(whitelisted.len(), 1);
        assert_eq!(whitelisted[0].track_id, 1);
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].track_id, 2);
    }

    #[test]
    fn bytetracker_identity_gate_never_blocks_matches_without_comparable_embeddings() {
        let mut tracker = ByteTracker::default();
        let face = |f: u64, x: f32, emb: Option<Vec<f32>>| FrameDetection {
            frame_index: f,
            kind: RedactionKind::Face,
            bbox: NormalizedBox {
                x,
                y: 0.30,
                w: 0.12,
                h: 0.16,
            },
            confidence: 0.9,
            embedding: emb,
        };

        // Track at x=0.40 built from an embedding-less detection (motion blur, embedder
        // offline): later detections match by IoU alone, however their embeddings look.
        // Track at x=0.70 whose stored mean has a different dimension than the detection's
        // embedding: the gate is skipped instead of refusing the match.
        tracker.update_frame(
            0,
            &[
                face(0, 0.40, None),
                face(0, 0.70, Some(vec![1.0, 0.0, 0.0])),
            ],
        );
        tracker.update_frame(
            1,
            &[
                face(1, 0.40, Some(vec![1.0, 0.0])),
                face(1, 0.70, Some(vec![1.0, 0.0])),
            ],
        );

        let (tracks, _) = tracker.finish();
        assert_eq!(tracks.len(), 2);
        assert_eq!(
            tracks[0].keyframes.len(),
            2,
            "embedding-less recovery still matched"
        );
        assert_eq!(
            tracks[1].keyframes.len(),
            2,
            "dimension mismatch must not block association"
        );

        // A confident same-box detection of a DIFFERENT person is still refused.
        let mut tracker = ByteTracker::default();
        tracker.update_frame(0, &[face(0, 0.40, Some(vec![1.0, 0.0]))]);
        tracker.update_frame(1, &[face(1, 0.40, Some(vec![-1.0, 0.0]))]);
        let (tracks, _) = tracker.finish();
        assert_eq!(
            tracks.len(),
            2,
            "an opposite-identity face must spawn a new track"
        );
    }

    #[test]
    fn bytetracker_rejoins_a_retired_fragment_instead_of_spawning_a_twin() {
        // The detector drops a plate for longer than the recovery window (retirement), then
        // finds the *same* plate nearby shortly after. Visually it is still one object, so
        // the re-appearance continues the original track instead of forking a twin chip.
        let mut tracker = ByteTracker {
            max_lost_frames: 10,
            rejoin_window_frames: 30,
            ..ByteTracker::default()
        };
        let plate = |f: u64| FrameDetection {
            frame_index: f,
            kind: RedactionKind::LicensePlate,
            bbox: NormalizedBox {
                x: 0.30,
                y: 0.60,
                w: 0.16,
                h: 0.08,
            },
            confidence: 0.9,
            embedding: None,
        };
        for f in (0..=50_u64).step_by(5) {
            tracker.update_frame(f, &[plate(f)]);
        }
        // No detections: the track retires at frame 65 (gap 15 > 10), holding its box.
        for f in (55..=70_u64).step_by(5) {
            tracker.update_frame(f, &[]);
        }
        // The plate re-appears within the rejoin window of its last confirmed detection
        // (75 - 50 = 25 ≤ 30).
        tracker.update_frame(75, &[plate(75)]);

        let (tracks, _) = tracker.finish();
        assert_eq!(
            tracks.len(),
            1,
            "the re-appearing plate must rejoin its retired track, not fork a twin"
        );
        let last_kf = tracks[0].keyframes.last().unwrap();
        assert_eq!(last_kf.frame_index, 75);
        // The held box bridges retirement to re-appearance, so no frame leaks unblurred.
        for f in 65..=75_u64 {
            assert_eq!(
                interpolate_boxes_for_frame(&tracks, f).len(),
                1,
                "frame {f} would export with the plate unblurred"
            );
        }
    }

    #[test]
    fn bytetracker_rejoin_respects_the_window_and_the_identity_gate() {
        let face = |f: u64, x: f32, emb: Vec<f32>| FrameDetection {
            frame_index: f,
            kind: RedactionKind::Face,
            bbox: NormalizedBox {
                x,
                y: 0.20,
                w: 0.10,
                h: 0.15,
            },
            confidence: 0.9,
            embedding: Some(emb),
        };

        // Beyond the rejoin window: a re-appearance starts a genuinely new track.
        let mut tracker = ByteTracker {
            max_lost_frames: 10,
            rejoin_window_frames: 30,
            ..ByteTracker::default()
        };
        for f in (0..=50_u64).step_by(5) {
            tracker.update_frame(f, &[face(f, 0.40, vec![0.6, 0.8])]);
        }
        for f in (55..=80_u64).step_by(5) {
            tracker.update_frame(f, &[]);
        }
        tracker.update_frame(100, &[face(100, 0.40, vec![0.6, 0.8])]); // 100-50 = 50 > 30 window
        let (tracks, _) = tracker.finish();
        assert_eq!(tracks.len(), 2, "a late re-appearance is a new track");

        // Inside the window but a DIFFERENT identity: the gate refuses the rejoin too.
        let mut tracker = ByteTracker {
            max_lost_frames: 10,
            rejoin_window_frames: 30,
            ..ByteTracker::default()
        };
        for f in (0..=30_u64).step_by(5) {
            tracker.update_frame(f, &[face(f, 0.40, vec![0.6, 0.8])]);
        }
        // Retires at frame 45 (gap 15 > 10); the creator never comes back.
        for f in (35..=50_u64).step_by(5) {
            tracker.update_frame(f, &[]);
        }
        // A bystander stands exactly where the retired creator's box was held, inside the
        // rejoin window (60 - 30 = 30 is the limit; use 55 to stay well inside it).
        tracker.update_frame(55, &[face(55, 0.40, vec![-0.8, 0.6])]);
        let (tracks, embs) = tracker.finish();
        assert_eq!(
            tracks.len(),
            2,
            "a bystander must never rejoin the retired creator's track"
        );
        let creator = tracks.iter().find(|t| t.track_id == 1).unwrap();
        assert!(
            cosine_similarity(&embs[&creator.track_id], &[0.6, 0.8]) > 0.99,
            "the retired track must keep the creator's identity"
        );
        let bystander = tracks.iter().find(|t| t.track_id == 2).unwrap();
        assert!(cosine_similarity(&embs[&bystander.track_id], &[-0.8, 0.6]) > 0.99);
    }

    #[test]
    fn bytetracker_rejoin_never_crosses_kinds_and_zero_disables_it() {
        let plate_det = |f: u64| FrameDetection {
            frame_index: f,
            kind: RedactionKind::LicensePlate,
            bbox: NormalizedBox {
                x: 0.30,
                y: 0.60,
                w: 0.16,
                h: 0.08,
            },
            confidence: 0.9,
            embedding: None,
        };
        let face_det = |f: u64| FrameDetection {
            frame_index: f,
            kind: RedactionKind::Face,
            bbox: NormalizedBox {
                x: 0.30,
                y: 0.60,
                w: 0.16,
                h: 0.08,
            },
            confidence: 0.9,
            embedding: None,
        };

        // Same box, different kind: no rejoin across kinds.
        let mut tracker = ByteTracker {
            max_lost_frames: 10,
            rejoin_window_frames: 30,
            ..ByteTracker::default()
        };
        tracker.update_frame(0, &[plate_det(0)]);
        tracker.update_frame(20, &[]);
        tracker.update_frame(25, &[face_det(25)]);
        let (tracks, _) = tracker.finish();
        assert_eq!(tracks.len(), 2, "a face never rejoins a plate's fragment");

        // Zero window disables the rejoin entirely.
        let mut tracker = ByteTracker {
            max_lost_frames: 10,
            rejoin_window_frames: 0,
            ..ByteTracker::default()
        };
        tracker.update_frame(0, &[plate_det(0)]);
        tracker.update_frame(20, &[]);
        tracker.update_frame(21, &[plate_det(21)]);
        let (tracks, _) = tracker.finish();
        assert_eq!(
            tracks.len(),
            2,
            "rejoin_window_frames = 0 disables the rejoin"
        );
    }

    #[test]
    fn bytetracker_highest_iou_matching_prevents_id_swap_and_unsorted_interp_is_safe() {
        let mut tracker = ByteTracker::default();
        // Frame 0: Track 1 at left, Track 2 slightly overlapping to the right.
        tracker.update_frame(
            0,
            &[
                FrameDetection {
                    frame_index: 0,
                    kind: RedactionKind::Face,
                    bbox: NormalizedBox {
                        x: 0.10,
                        y: 0.10,
                        w: 0.20,
                        h: 0.20,
                    },
                    confidence: 0.9,
                    embedding: Some(vec![1.0, 0.0]),
                },
                FrameDetection {
                    frame_index: 0,
                    kind: RedactionKind::Face,
                    bbox: NormalizedBox {
                        x: 0.22,
                        y: 0.10,
                        w: 0.20,
                        h: 0.20,
                    },
                    confidence: 0.9,
                    embedding: Some(vec![0.0, 1.0]),
                },
            ],
        );
        // Frame 1: Put Track 2's detection FIRST, slightly overlapping Track 1, and Track 1's exact box SECOND.
        // Highest-IoU-first matching must assign each detection to its exact overlapping track without swapping IDs.
        tracker.update_frame(
            1,
            &[
                FrameDetection {
                    frame_index: 1,
                    kind: RedactionKind::Face,
                    bbox: NormalizedBox {
                        x: 0.21,
                        y: 0.10,
                        w: 0.20,
                        h: 0.20,
                    },
                    confidence: 0.9,
                    embedding: Some(vec![0.0, 1.0]),
                },
                FrameDetection {
                    frame_index: 1,
                    kind: RedactionKind::Face,
                    bbox: NormalizedBox {
                        x: 0.10,
                        y: 0.10,
                        w: 0.20,
                        h: 0.20,
                    },
                    confidence: 0.9,
                    embedding: Some(vec![1.0, 0.0]),
                },
            ],
        );
        let (tracks, embs) = tracker.finish();
        assert_eq!(tracks.len(), 2);
        assert!(cosine_similarity(&embs[&1], &[1.0, 0.0]) > 0.99);
        assert!(cosine_similarity(&embs[&2], &[0.0, 1.0]) > 0.99);

        // Unsorted keyframes must never panic in interpolate_boxes_for_frame.
        let unsorted = RedactionTrack {
            track_id: 99,
            kind: RedactionKind::Face,
            enabled: true,
            whitelisted: false,
            keyframes: vec![
                RedactionKeyframe {
                    frame_index: 20,
                    bbox: NormalizedBox {
                        x: 0.4,
                        y: 0.2,
                        w: 0.1,
                        h: 0.1,
                    },
                    confidence: 0.9,
                },
                RedactionKeyframe {
                    frame_index: 10,
                    bbox: NormalizedBox {
                        x: 0.2,
                        y: 0.2,
                        w: 0.1,
                        h: 0.1,
                    },
                    confidence: 0.9,
                },
            ],
        };
        let boxes = interpolate_boxes_for_frame(&[unsorted], 15);
        assert_eq!(boxes.len(), 1);
        assert!((boxes[0].x - 0.3).abs() < 1e-4);
    }

    #[test]
    fn prob_map_connected_components_extracts_text_box() {
        let w = 64;
        let h = 32;
        let mut map = vec![0.0_f32; w * h];
        for y in 10..20 {
            for x in 12..44 {
                map[y * w + x] = 0.85;
            }
        }
        let boxes = image_ops::extract_text_boxes_from_prob_map(&map, w, h, 0.3, 0.5);
        assert_eq!(boxes.len(), 1);
        assert!(boxes[0].0.w > 0.45);
        assert!(boxes[0].1 > 0.8);
    }

    #[test]
    #[ignore = "downloads default lightweight ONNX vision models and verifies live inference I/O"]
    fn live_vision_onnx_models_smoke_test() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mgr = ModelManager::default();
        for task in [
            ModelType::FaceDetector,
            ModelType::FaceEmbedder,
            ModelType::PlateDetector,
            ModelType::ScreenOcrDet,
            ModelType::ScreenOcrRec,
        ] {
            rt.block_on(mgr.ensure_model(task)).unwrap();
        }

        let engine = LocalVisionEngine::from_model_manager(&mgr);
        let frame = DecodedFrame {
            frame_index: 0,
            width: 320,
            height: 240,
            rgba: vec![180u8; 320 * 240 * 4],
        };
        let cfg = ShieldConfig {
            detect_plates: true,
            detect_faces: true,
            detect_screen_pii: true,
            detect_qr: true,
            ..ShieldConfig::default()
        };
        let dets = engine.detect_frame_rgba(&frame, &cfg).unwrap();
        // Verify SFace embedder explicitly produces a 128-dim L2-normalized embedding.
        #[cfg(feature = "onnx")]
        {
            let mut bundle = detectors::OnnxDetectorBundle::load(&engine, &cfg).unwrap();
            let emb = bundle
                .embed_face_sface(
                    &frame,
                    NormalizedBox {
                        x: 0.25,
                        y: 0.25,
                        w: 0.5,
                        h: 0.5,
                    },
                )
                .unwrap();
            assert_eq!(emb.len(), 128);
            let norm: f32 = emb.iter().map(|v| v * v).sum::<f32>().sqrt();
            assert!((norm - 1.0).abs() < 1e-3);

            // Verify PP-OCRv3 mobile recognizer executes cleanly on a text-line crop.
            let _recognized = bundle
                .recognize_text_crop_ppocr(
                    &frame,
                    NormalizedBox {
                        x: 0.1,
                        y: 0.1,
                        w: 0.6,
                        h: 0.15,
                    },
                )
                .unwrap();
        }
        let _ = dets;
    }

    /// Writes an executable fake `ffprobe` script that echoes a fixed body (mirrors the
    /// media-engine test harness) so the scan-clock resolve rule can be exercised without a
    /// real container file.
    #[cfg(unix)]
    fn write_fake_ffprobe(body: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tinycut_shield_ffprobe_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir for fake ffprobe");
        let script = dir.join("fake-ffprobe.sh");
        std::fs::write(&script, format!("#!/bin/sh\ncat <<'TINYCUT_EOF'\n{body}\nTINYCUT_EOF\n"))
            .expect("write fake ffprobe");
        let mut perms = std::fs::metadata(&script).expect("stat fake ffprobe").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).expect("chmod fake ffprobe");
        (dir, script)
    }

    /// Writes an executable POSIX shell script standing in for `ffmpeg`, so the sampled-frame
    /// stream can be driven without a real encode.
    #[cfg(unix)]
    fn write_fake_ffmpeg(dir: &std::path::Path, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("fake-ffmpeg.sh");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write fake ffmpeg");
        let mut perms = std::fs::metadata(&path)
            .expect("stat fake ffmpeg")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("chmod fake ffmpeg");
        path
    }

    /// An unprobed ref (`fps: 0` — hand-edited workspace JSON, or an audio-only probe result
    /// carried into a video flow) used to make the sampled stream count *sampled* frames:
    /// keyframes landed at 1/6..1/5 of the true rate and every downstream consumer
    /// (burn-in interpolation, cut-aware redaction XML, timeline ms) read them on the export
    /// clock — redactions at the wrong timeline position, a privacy leak past the first
    /// second of every clip. The scan must resolve the container's real rate and stamp it on
    /// the ref it decodes, so indices land on the export clock.
    #[cfg(unix)]
    #[test]
    fn unprobed_ref_scan_indices_land_on_the_resolved_container_clock() {
        let (dir, ffprobe) = write_fake_ffprobe("avg_frame_rate=25/1\nr_frame_rate=25/1");
        // An endless zero stream: the sampled stream reads raw RGBA frames until dropped.
        let ffmpeg = write_fake_ffmpeg(&dir, "cat /dev/zero");
        let extractor =
            FfmpegMediaExtractor::new(ffmpeg.to_str().unwrap(), ffprobe.to_str().unwrap());
        let media = MediaRef {
            id: uuid::Uuid::new_v4(),
            path: "/tmp/tinycut-unprobed-scan.mp4".into(),
            duration_ms: 60_000,
            width: 64,
            height: 48,
            fps: 0.0,
        };

        let scan_media = resolve_scan_media_ref(&extractor, &media);
        assert_eq!(scan_media.fps, 25.0, "the scan clock is the probed container rate");
        assert_eq!(scan_media.path, media.path);
        assert_eq!((scan_media.width, scan_media.height), (64, 48));

        let mut stream = extractor
            .stream_sampled_frames_rgba(&scan_media, 6.0, 64)
            .unwrap();
        let f0 = stream.next().unwrap().unwrap();
        let f1 = stream.next().unwrap().unwrap();
        let f2 = stream.next().unwrap().unwrap();
        assert_eq!(f0.frame_index, 0);
        assert_eq!(
            f1.frame_index, 4,
            "the second 6 fps sample is source frame round(25/6) = 4, not sample 1"
        );
        assert_eq!(f2.frame_index, 8);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The raw ref (the bug's input) counts sampled frames — kept as an executable
    /// documentation of the divergence the fix removes.
    #[cfg(unix)]
    #[test]
    fn raw_unprobed_ref_counts_sampled_frames_which_is_what_the_fix_avoids() {
        let dir = std::env::temp_dir().join(format!("tinycut_shield_raw_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let ffmpeg = write_fake_ffmpeg(&dir, "cat /dev/zero");
        let extractor = FfmpegMediaExtractor::new(ffmpeg.to_str().unwrap(), "/nonexistent-ffprobe");
        let media = MediaRef {
            id: uuid::Uuid::new_v4(),
            path: "/tmp/tinycut-unprobed-raw.mp4".into(),
            duration_ms: 60_000,
            width: 64,
            height: 48,
            fps: 0.0,
        };
        let mut stream = extractor
            .stream_sampled_frames_rgba(&media, 6.0, 64)
            .unwrap();
        assert_eq!(stream.next().unwrap().unwrap().frame_index, 0);
        assert_eq!(stream.next().unwrap().unwrap().frame_index, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A ref with a usable fps is its own clock: the scan must never probe past it (a fresh
    /// probe of a mistagged file must not override what the probe-once flow already recorded).
    #[test]
    fn scan_clock_prefers_a_usable_ref_fps_over_any_probe() {
        let extractor = FfmpegMediaExtractor::new("ffmpeg", "/nonexistent-ffprobe");
        let media = MediaRef {
            id: uuid::Uuid::new_v4(),
            path: "/tmp/tinycut-probed-ref.mp4".into(),
            duration_ms: 60_000,
            width: 1920,
            height: 1080,
            fps: 24.0,
        };
        assert_eq!(resolve_scan_media_ref(&extractor, &media).fps, 24.0);
    }
}
