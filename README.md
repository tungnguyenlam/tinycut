<div align="center">

<img src="./assets/banner.svg" alt="TinyCut — fast, local-first AI tricks for creators" width="100%"/>

[![License: AGPL-3.0](https://img.shields.io/badge/license-AGPL--3.0--or--later-blue.svg)](./LICENSE)
![Rust](https://img.shields.io/badge/Rust-2024_edition-orange?logo=rust&logoColor=white)
![Tauri](https://img.shields.io/badge/Tauri-v2-24C8DB?logo=tauri&logoColor=white)
![SolidJS](https://img.shields.io/badge/SolidJS-TypeScript-2C4F7C?logo=solid&logoColor=white)
![wgpu](https://img.shields.io/badge/GPU-wgpu--red-ED8B00)
![ONNX](https://img.shields.io/badge/ML-ONNX_Runtime-005CED?logo=onnx&logoColor=white)
![Platforms](https://img.shields.io/badge/platforms-macOS%20%7C%20Windows%20%7C%20Linux-555)

[📽 Demo](./demo/tinycut_demo.mp4) · [🚀 Quick Start](#-quick-start) · [🏗 Architecture](#-architecture) · [⌨ Shortcuts](#-keyboard-first-editing) · [📖 Baseline Spec](./BASELINE.md) · [🔁 Workflow](./WORKFLOW.md)

</div>

## Contents

<details open>
<summary><b>Table of contents</b></summary>

- [What is TinyCut?](#-what-is-tinycut) · [Why TinyCut?](#-why-tinycut)
- [Feature Pillars](#-feature-pillars) · [Privacy Guarantees](#-privacy-guarantees-hard-rules)
- [Architecture](#-architecture) · [Quick Start](#-quick-start)
- [Keyboard-First Editing](#-keyboard-first-editing) · [Exports](#-one-click-exports)
- [Roadmap](#-roadmap) · [Rollout](#-audience-rollout) · [Docs](#-documentation) · [Contributing](#-contributing) · [License](#%EF%B8%8F-open-core--license)

</details>

## 🎬 What is TinyCut?

TinyCut is a **Rust-first, cross-platform creator utility** for YouTube, TikTok, Reels, podcasts, and screen recordings. It kills the painful, repetitive pre-edit and post-edit bottlenecks — turning a raw take into clean, captioned, privacy-safe footage **without anything ever leaving your machine**.

> 🌍 English-first for global creators, expanding country by country with localized ASR packs, regional plate & PII detectors, and native IME support.

▶ **[Watch the 45-second demo](./demo/tinycut_demo.mp4)** — every feature below in action (media licensed [CC BY, see attribution](./demo/ATTRIBUTION.md)).

## 🤔 Why TinyCut?

| | TinyCut | Cloud AI editors |
|---|---------|------------------|
| **Privacy** | 100% on-device by default; air-gapped build possible | Footage uploaded to third parties |
| **Cost** | Free, MIT/Apache model weights only | Subscription per export minute |
| **Speed** | Local pipeline, no upload/download waits | Bounded by upload bandwidth & queue |
| **Auditable** | PII scrubber & NDA lock are open source, feature-gated | Black box |
| **Ownership** | AGPL, self-host, fork, point at any `/v1` server | Locked to vendor |

## ✨ Feature Pillars

<table>
<tr>
<td width="50%">

### 🎙 Smart Subtitles & Auto-Cut
- **Local Whisper ASR** + LLM cleanup — punctuation, casing, brand names restored
- **Personal Glossary** — every correction you make trains the next run, instantly
- **NLE-grade editor** — split, retime, drag cues, A/B loop review, find & replace
- **Smart jump-cuts** — silences & bad takes detected via VAD, guard-railed so a jumpy boundary never clips a word
- Import **SRT / VTT / ASS / JSON** round-trips with word-level timings intact

</td>
<td width="50%">

### 🛡 Visual Privacy Shield
- **License plates** — car & motorbike, blur / pixelate / solid mask via `wgpu`
- **Bystander face blur** with a **Creator Whitelist** — your face stays unblurred
- **On-screen PII detection** — emails, API keys (`sk-…`, `ghp_…`, `AKIA…`), JWTs, QR codes, addresses
- **Zero-leak tracking** — +10% box padding, ±3-frame temporal padding, ~1 s occlusion recovery

</td>
</tr>
<tr>
<td>

### 🔊 Spoken PII Auto-Beep
- Spoken emails, phone numbers & API keys detected from the transcript and **auto-beeped** with zero-leak padding
- Digit-by-digit dictation (*"zero nine one two…"*) and word-by-word emails (*"john dot doe at…"*) caught too
- Audio-only files jump-cut straight to a censor-preserving **M4A**

</td>
<td>

### ☁️ Optional Cloud Boost
- Versioned, auditable **`/v1` HTTP/JSON protocol** — point `TINYCUT_API_BASE_URL` at any compatible server
- OTA model manifests with SHA-256 pinning & resumable downloads
- Compile with `--no-default-features` for a **fully air-gapped build** — the network code is feature-gated and open for audit

</td>
</tr>
</table>

## 🔒 Privacy Guarantees (Hard Rules)

| # | Guarantee |
|---|-----------|
| 1 | **Default = 100% offline.** Zero telemetry without explicit opt-in. |
| 2 | **Per-project NDA lock** — enforced in Rust, blocks cloud + telemetry for embargoed projects. |
| 3 | **Compile-time strip** — `cloud-boost` and `telemetry` are Cargo features; air-gapped builds remove them entirely. |
| 4 | **On-device PII scrubber** — emails, keys, JWTs, credentials scrubbed locally before any opt-in sync. |
| 5 | **Explicit queue sync** — data only leaves on "Sync now"; the local queue is capped and FIFO-evicted. |
| 6 | **One-click right-to-erasure** — "Erase My Data" wipes local state and retires the anonymous client id. |
| 7 | **Commercial-safe weights** — every default model is MIT or Apache-2.0. |

## 🏗 Architecture

```mermaid
flowchart TB
    subgraph UI ["Studio UI (apps/)"]
        WEB["ui-web<br/>SolidJS + Vite + TypeScript<br/>60fps canvas overlay · waveform timeline"]
        SHELL["ui-shell<br/>Tauri v2 native host<br/>(tauri-specta bindings)"]
        WEB --> SHELL
    end

    subgraph CORE ["Rust Core Workspace (crates/)"]
        CD["core-domain<br/>shared types · InferenceBackend<br/>protocol (v1) wire DTOs"]
        ME["media-engine<br/>decode · preview proxy<br/>waveforms · jump-cut render"]
        AA["ai-audio<br/>Whisper ASR · Silero-VAD<br/>glossary fixer"]
        VS["vision-shield<br/>YuNet · SFace · RT-DETRv2<br/>PP-OCR · rqrr QR"]
        GC["gpu-compositor<br/>wgpu blur / pixelate<br/>CPU fallback"]
        EE["export-engine<br/>SRT · VTT · ASS · FCPXML<br/>EDL · CSV · JSON · alpha mask"]
        LS["local-store<br/>SQLite projects · glossary<br/>face whitelists"]
        MH["model-hub<br/>SHA-256-verified<br/>model downloads"]
        SC["sync-client<br/>PII scrubber · NDA lock<br/>feature-gated /v1 client"]
    end

    SHELL --> CORE
    CORE --> CD
    SC -. "opt-in only" .-> CLOUD(["☁️ any /v1 server<br/>(private repo)"])
```

<details>
<summary><b>📦 Workspace layout</b></summary>

<br/>

| Crate | Role |
|-------|------|
| `crates/core-domain` | Lightweight shared domain structs (`Transcript`, `RedactionTrack`, `EditDiff`, `ModelManifest`), `InferenceBackend` trait, optional `specta` TypeScript derives, versioned `v1` wire DTOs |
| `crates/model-hub` | Local model downloader, SHA-256 verification, cache manager (`~/.tinycut/models`) |
| `crates/media-engine` | Streaming RGBA frame decode, cached WebView preview proxy (H.264/AAC), waveform peaks, Smart Proxy builder (Opus / 720p@12fps), audio slicer, streaming video writer |
| `crates/ai-audio` | Local ASR (`whisper-rs` GGML), Silero-VAD (`ort` ONNX), extensible `SubtitleFixer` + deterministic glossary fixer |
| `crates/vision-shield` | Streaming ONNX detectors (YuNet, SFace, RT-DETRv2, PP-OCR), pure-Rust QR (`rqrr`), Creator Face Whitelist, zero-leak padding |
| `crates/gpu-compositor` | Cross-platform `wgpu` blur / pixelate / mask shaders with persistent buffer reuse and deterministic CPU fallback |
| `crates/export-engine` | SRT, WebVTT, ASS, FCPXML, Premiere XML, DaVinci EDL, TXT, CSV, JSON, and alpha-mask exporters |
| `crates/local-store` | Local SQLite persistence for projects, glossary, face whitelists, and the offline opt-in queue |
| `crates/sync-client` | On-device PII scrubber, NDA privacy lock, feature-gated (`cloud-boost`, `telemetry`) HTTP client for any `/v1` server |
| `apps/ui-web/` | SolidJS + Vite + TypeScript Studio frontend with `tauri-specta` bindings, 60fps `<canvas>` redaction overlay, waveform timeline, IME-safe editing |
| `apps/ui-shell/src-tauri/` | Tauri v2 native desktop host exposing all crates via `tauri-specta` |

</details>

## 🚀 Quick Start

### 1 · Core Rust workspace

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# Feature-gate hygiene
cargo check -p tinycut-core-domain --no-default-features
cargo check -p tinycut-core-domain --features spectro
cargo check -p tinycut-sync-client --no-default-features
```

### 2 · Tauri v2 + SolidJS Studio app

```bash
pnpm --dir apps/ui-web install
cargo install tauri-cli --locked          # ⚠️ --locked is required (see below)
cd apps/ui-shell/src-tauri
cargo tauri dev
```

> [!WARNING]
> Two gotchas before you run:
>
> - **`--locked` is required.** `tauri-cli` depends on `minisign = "0.10"`, but patch `0.10.1` changed `generate_encrypted_keypair` to take an extra `KeyAlgorithm` argument — a fresh resolution fails with `E0061`. `--locked` reuses the CLI's published lockfile, pinning the working `minisign 0.10.0`.
> - **Run `cargo tauri dev` from `apps/ui-shell/src-tauri`, not the repo root.** The root workspace `exclude`s that crate, so it is its own workspace root and the only place `tauri.conf.json` is reachable from.

## ⌨ Keyboard-First Editing

Built for flow state — the whole timeline is operable without touching the mouse:

| Key | Action | Key | Action |
|-----|--------|-----|--------|
| `S` | Split cue at playhead | `I` | Insert cue for missed phrases |
| `[` `]` | Trim cue edge to playhead | `⌘/Ctrl F` | Find (add `⌥` for replace) |
| `{` `}` | A/B loop review points | `R` | Loop whole timeline |
| `Home` `End` | Jump to start / end | `0` | Fit timeline to view |
| `Esc` | Deselect (sheets close first) | `⌘/Ctrl Z` | Named undo steps for every edit |

Cue chips drag along the timeline to retime, with draggable in/out handles, magnetic frame-snap, and SMPTE ⇄ wall-clock timecode flip.

## 📤 One-Click Exports

| Captions | NLE | Data |
|----------|-----|------|
| `SRT` · `WebVTT` · `ASS` | `FCPXML` · Premiere `XML` · DaVinci `EDL` | `TXT` · `MD` · `CSV` · `JSON` (word-level timings) |

All caption exports run a readability pass (auto re-wrap + split of over-long cues); NLE formats are **cut-aware** — jump cuts remap keyframes onto the post-cut timeline. Audio-only media exports a censor-preserving **M4A / MP3 / WAV** jump-cut. Formula-injection-safe CSV, chronological renumbering, and zero-length-cue suppression are handled for you.

## 🛣 Roadmap

- [x] **v0.1 — Desktop MVP** — macOS · Windows · Linux: local subtitles, Personal Glossary, 1-click Privacy Shield, GPU burn-in, Tauri v2 / SolidJS Studio
- [ ] **v0.2 — Cloud Boost client & OTA model manifests** — `CloudBoostBackend` transport, Smart Proxy offloading, signed manifest updates over `/v1`
- [ ] **v0.3 — Mobile expansion** — thin SwiftUI / Jetpack Compose shells over the Rust core via **UniFFI**, single-model-in-RAM swapping
- [ ] **v0.4 — Pro integrations** — screen-recording PII detector, spoken PII auto-beep, alpha-mask / keyframed XML export

## 🌍 Audience Rollout

| Phase | Locales | Highlights |
|-------|---------|------------|
| **1 — Launch** | `en-US` `en-GB` `en-AU` `en-CA` | English ASR + glossary, global plate redaction, face blur, PII shield |
| **2 — East & SE Asia** | `vi-VN` `ja-JP` `ko-KR` | Code-switching, motorbike plates, regional phone/ID PII, IME-safe editing |
| **3 — Europe & LATAM** | `es-ES` `fr-FR` `de-DE` `pt-BR` | Regional plate formats, EU/LATAM PII patterns, localized typography |

## 📚 Documentation

| Doc | What's inside |
|-----|---------------|
| [**BASELINE.md**](./BASELINE.md) | Full product & technical specification and the public `/v1` API contract |
| [**WORKFLOW.md**](./WORKFLOW.md) | Local creator runtime, Smart Proxy & privacy gate, engineering workflows |
| [**AGENTS.md**](./AGENTS.md) | Contributing rules, verification checks, and repo boundary |

## 🤝 Contributing

Contributions are welcome! Before opening a PR:

1. Read [AGENTS.md](./AGENTS.md) for the verification checklist and repo boundary rules.
2. Make sure `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, and the feature-gate checks pass.
3. Keep `core-domain` WASM-clean (`default-features = false`) and `sync-client` auditable behind its feature gates.

## ⚖️ Open-Core & License

TinyCut's client, on-device AI pipelines, and versioned `v1` wire contract in this repo are 100% open source under **[AGPL-3.0-or-later](./LICENSE)**. Hosted Cloud Boost infrastructure, telemetry storage, GPU inference workers, and model training live in a separate **private** repository — the client-side privacy boundary is fully auditable here, including an air-gapped `--no-default-features` build.

---

<div align="center">

**Built with 🦀 Rust by creators, for creators.**

*If TinyCut saves you an hour of beeping out your own phone number, ⭐ star the repo.*

</div>