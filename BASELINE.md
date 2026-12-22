# TinyCut — Open-Source Client Baseline & Protocol Spec

> **Tagline:** Fast, local-first AI tricks for creators—clean subtitles, smart cuts, and instant visual/audio privacy protection, all offline by default with an optional open Cloud Boost protocol.

---

## 1. Product Vision & Positioning

**TinyCut** is a Rust-first, cross-platform creator utility targeting **macOS, Windows, Linux, iOS, iPadOS, and Android**. It solves painful, repetitive pre-edit and post-edit bottlenecks for video creators (YouTube, TikTok, Reels, Podcasts, street vlogs, and tech screen recordings), launching **English-first for global creators** (`en-US`, `en-GB`, `en-AU`, `en-CA`) and expanding **country by country** with localized ASR/glossary packs, regional license-plate & PII detectors, and native IME support.

### Core Principles
1. **Local-First by Default:** Every core feature runs 100% on-device with zero internet required after downloading open weights.
2. **Instant Personalization (Day-1 Value):** User subtitle corrections immediately train a local **Personal Glossary** (SQLite) injected into future runs—users feel the app get smarter on their very next video.
3. **Visual Privacy Shield + Creator Whitelist:** Automatically blurs 1-line car plates, 2-line motorbike plates, bystander faces (while keeping the creator's own face unblurred), and on-screen PII leaks.
4. **Open, Auditable Privacy Boundaries:** The NDA lock (`Project::allow_cloud_or_telemetry`) and on-device PII scrubber (`tinycut_sync_client::scrub_pii`) live in this open-source repo so any user can inspect and verify them, or compile an air-gapped build with `--no-default-features`.
5. **Decoupled Cloud Protocol:** Optional Cloud Boost and strictly opt-in telemetry communicate over a versioned `/v1` HTTP/JSON protocol defined in `crates/core-domain/src/protocol.rs`. Hosted inference, storage, and training live outside this client repository.

---

## 2. Core Feature Pillars

### Pillar 1: Smart Subtitles & Auto-Cut (Audio / Text)
- **Preview Volume:** a compact slider beside the mute button (`V`) sets the preview playback level (0–100%), persisted in Studio settings. Dragging it away from silence unmutes, and unmuting (key, button, or palette) from a zeroed slider restores full level, so audio never stays silent against the user's intent; the element mute flag stays authoritative, so the Spoken PII auto-mute at beeped segments is never bypassed.
- **Local Transcription & Cleanup:** Local ASR (`Whisper`) followed by a compact local post-processing LLM (`Qwen2.5`) that restores punctuation, capitalization, technical/brand names, and clean subtitle line-breaks. Long takes are decoded in VAD-derived windows below Whisper's 30 s limit, and those windows are guaranteed disjoint — a window's context pad is clamped to the previous window's end, so no sample is ever decoded twice and continuous speech over 25 s no longer repeats a phrase at each split seam. Non-speech Whisper hallucinations are dropped too: a segment whose whole text is a well-known boilerplate line ("Thank you for watching.", "Subtitles by Amara.org", …) *and* sits in detected silence or the silent tail Whisper pads short chunks with never reaches the transcript, while a real spoken "thank you" over a speech region is always kept.
- **Interactive Subtitle & Diff Editor:** Fast keyboard-driven timeline/text editor to fix typos, split/merge lines, one-click cleanup of consecutive duplicates, overlapping cue timings (each earlier cue trims flush to the next cue's start; a pair sharing the same start time can only be separated by collapsing a cue to zero length, so it is left untouched, reported as unresolved, and left for a manual retime), lowercase-first lines (one-click **Capitalize** raises each line's *true* first letter — a line opening with an accented or Vietnamese letter is capitalized in place, the same `to_uppercase` the Rust fixer applies (`éclair` → `Éclair`, `đi` → `Đi`), instead of hunting the first ASCII letter and capitalizing it mid-word (`"éclair"` used to become `"éClair"`); camelCase brands (`iPhone`, `eBay`), digit-first lines (`1080p footage`), and caseless scripts (CJK) stay untouched), too-fast lines (extended to a comfortable reading speed), flash-short lines (any cue under the recommended ~500 ms on-screen minimum is held for the full window, capped at the next cue's start so it can never create an overlap), mid-sentence ASR splits (`Splits` cleanup folds adjacent cues back into one line when the gap is ≤250 ms, the speaker matches, the earlier line has not ended a sentence yet, and the pair runs forwards in time — a time-reversed pair left by reordering lines is never folded — the merged cue spans both parts, its end the later of the two ends, so a following line temporally contained in the earlier one (an ASR overlap, a hand trim, or a drag) never pulls the kept cue's end backwards and strands its word timings past the claimed end — a beep arm on an absorbed line transfers to the merged cue), keyboard edge-trim of cue in/out points to the playhead (`[` / `]`), NLE-style splitting of the selected cue at the playhead (`S`, falling back to a word-midpoint split), insertion of a brand-new cue for phrases ASR missed (`I`, or a **double-click on empty subtitle-lane space**, which drops the line exactly at the clicked time and parks the playhead on it — clamped against the *temporally* neighbouring cues rather than the list neighbours, so it never overlaps an existing line even after lines were reordered), one-click re-wrap of over-long lines (>42 chars/line) at word boundaries, a reading-speed "fit end to text" suggestion after manual retimes (stretches a retyped cue to a comfortable ~17 cps without spilling into the next line), strip filler words (`uh`, `um`, `er`, plus regional packs as countries roll out — punctuation glued to a filler still counts, and a cue made only of fillers is left intact rather than emptied), a click-to-flip transport timecode readout (SMPTE frames `HH:MM:SS:FF` ⇄ wall clock `HH:MM:SS.mmm`, persisted in Studio settings — the SMPTE readout counts real frames at the exact media rate, so on NTSC footage (23.976/29.97/59.94) the on-screen timecode matches the NLE/EDL timecode for the same instant instead of drifting ~3.6 s per hour, and a broken rate reads 30 fps rather than `NaN` — and that one fallback drives every live-UI frame↔time computation too (`safeFrameRate`), so an unprobed (`fps: 0`) or `NaN`-rated ref is never scrubbed on a 1 fps grid nor paints `NaN` frame counts into the timeline, scrub readouts, or label-correction telemetry — the Shift+arrow frame-seek shortcut snaps and steps on that same resolved grid, so a low-frame-rate ref (a sub-1 fps VFR capture) moves exactly one frame per keypress instead of two or three, a broken rate still reads the shared 30 fps instead of poisoning the playhead with `NaN`), a floating transport capsule that brackets playback with one-click **Jump to start** / **Jump to end** buttons mirroring the `Home` / `End` keys (each labelled with its shortcut, and both resolving the same end-of-timeline target so a click and the key never disagree), plus NLE-style Escape deselect — `Esc` releases the selected line once no sheet, palette, or mask drag claims the key. Timeline cue chips truncate with a trailing ellipsis at narrow zoom (full text stays on hover and for screen readers) instead of being sliced mid-word, and can be **dragged along the timeline to retime a cue** (duration and word timings move with it, frame-snapped when magnetic scrubbing is on, stopped at t=0 and at the end of the media, one `Ctrl/⌘+Z` to undo) while a plain click still selects the line (a double-click that lands on a chip keeps that select/retime gesture, so it never spawns a cue underneath it), and each chip carries **draggable in / out-point handles** that resize the cue by hand instead of parking the playhead first — clamped at t=0, at the end of the media, at the neighbouring cue, and at the 100 ms minimum cue length, reported as one named `Ctrl/⌘+Z` step. The timeline toolbar pairs zoom in/out/reset with a one-click **fit to view** (`Fit` button or `0`) that rescales the whole media duration across the viewport while keeping the playhead visible. Playback eases the viewport forward to follow the playhead, and a **discrete seek** — clicking a timeline cue chip or subtitle row, arrow-key / `Home` / `End` / `PageUp` / `PageDown` transport, or a palette or search jump — scrolls the timeline to reveal the playhead in a single step rather than leaving it off-screen under the track headers.
- **Subtitle Find & Replace:** `⌘F` search gains a replace row (`⌘⌥F` or the toolbar toggle): **Replace** swaps the focused match (Enter), **Replace all** sweeps every filtered line in one named `Ctrl/⌘+Z` step. The match count always equals the on-screen highlights, an empty replacement deletes, and `raw_asr` + word timestamps stay untouched as the ASR record. Matching runs on a length-safe case fold mapped back onto the original line, so a length-changing fold (the Turkish dotted capital `İ` lowercases to two UTF-16 units) can never drift the highlights or splice a replace onto its neighbours.
- **A/B Loop Review (`{` / `}`):** place a loop point at the playhead (`{` = A, `}` = B) and the passage between them repeats — in demo playback and real-video preview alike — for tight review of a beep, a retime, or a hard word. A point placed across its partner swaps the pair instead of destroying the range, spans under 100 ms are refused rather than armed, the transport chip shows the armed span and clears the pair in one click, and switching projects drops the points (they are absolute timestamps of the previous media). Distinct from whole-timeline loop playback (`R`).
- **Import Existing Subtitles (SRT / VTT / ASS / TinyCut JSON):** the Subtitles panel's **Import** button (or **Import SRT / VTT / ASS / JSON…** in the empty state) brings an existing SubRip, WebVTT, ASS/SSA, or TinyCut machine-readable `.json` transcript in as the project transcript instead of re-running ASR: format is auto-detected, comma *or* dot milliseconds, WebVTT's hour-optional timestamps and positioning directives, and ASS centisecond timestamps are accepted — and a timestamp's `.mmm` fraction is optional on the SRT/VTT grammar (the WebVTT parsers in browsers and ffmpeg treat it as optional), so a caption file whose timing lines are integer seconds (`00:01 --> 00:03`) imports instead of having every block rejected as an invalid timing line, `NOTE`/`STYLE`/`REGION` blocks, cue identifiers, and ASS `Comment:` lines are skipped, a leading WebVTT `<v Name>` voice span or ASS `Name` field becomes the imported line's speaker, ASS override tags (`{\pos…}`, `{\i1}`) are dropped while `\N` line breaks, `\h` hard spaces, and the exporters' literal-brace escapes (`\{`/`\}` → `{`/`}`, so an exported script re-imports verbatim) survive, and every stored line-edge trim uses the same Rust `White_Space` parity as the exporters — U+FEFF (zero-width no-break space, ubiquitous in text copied from Word/Teams/PDF) is *not* Unicode whitespace while JS `.trim()` silently drops it — so a BOM character TinyCut's own exports keep in cue text, a `<v Name>` voice-span speaker, or an ASS `Name` field comes back character-identical on re-import, inline tags are stripped **only when they are spec-defined presentation tags** — `<b>`/`<i>`/`<u>`, `<ruby>`/`<rt>`, `<c>`/`<c.yellow>`, `<v Name>`, and embedded `<00:00.000>` timestamp tags — so literal caption content like `if a < b and c > d` or `score 3<5>2` survives an import round-trip verbatim instead of being silently eaten, out-of-order cues are sorted chronologically, and malformed blocks are counted in the toast rather than failing the file. TinyCut's own `.json` export round-trips completely — speakers, line breaks, and **word-level ASR timings** come back (sanitized against the persisted schema like a project-file import, so a hand-edited word row can never reach karaoke highlight or the narrowed beep windows; a foreign or unsupported `version` is refused with a clear message) — while SRT/VTT/ASS imports keep word timings empty (the file is the ASR record). One `Ctrl/⌘+Z` restores the previous transcript, and Spoken PII auto-arm applies to imported lines like any other.
- **Instant Personal Glossary:** Corrected terms (e.g., `"clawed code"` → `"Claude Code"`, `"curser"` → `"Cursor"`) are stored locally in SQLite and injected into ASR `initial_prompt`/hotwords and the LLM prompt on subsequent projects. The whole glossary round-trips as a versioned `tinycut-glossary` JSON file (Export / Import in the Glossary panel): imports are validated row by row — malformed rows are skipped and reported, duplicate spoken variants collapse case-insensitively (later row wins), and the plan previews how many terms are new versus re-pointed before a single upsert, capped at 1,000 terms per file. Subtitle cleanup reports **which terms it applied**: the fix-complete toast names up to three rewritten terms with their match counts (or says none matched), computed from the same span-locked single pass the applier runs — so it can never claim a term the cleanup did not change — and the report is a command (`glossary_apply_report_cmd`) reading the same store entries and `enableGlossaryInjection` setting the fixer honors. An expanded line also diffs the raw ASR pass, the LLM draft, and the final text into one-click glossary suggestion pills; a standalone punctuation token — the ` . ` / ` - ` pause tokens punctuation-restoring ASR emits — never joins a suggested spoken or preferred term, so a pill always offers the clean words that were actually said, never a space-padded variant the trimmed store row and the pill's saved-state check would disagree about.
- **Karaoke Word Highlight:** the burn-in subtitle preview overlay lights the word being spoken at the playhead (ASR word timings, toggle in *Settings → Stage & Inspector Interface*). The chunks reassemble the exact line text — punctuation stays attached, line breaks preserved — and lines without usable word timings (imported SRT/VTT/ASS, LLM rewraps, manual retypes) fall back to plain text rather than guessing. The lit word is the one whose start is latest at or before the playhead, so a merged cue — whose concatenated word timings are deliberately kept in part order, not time order — still lights the word actually being spoken instead of stranding the highlight on the parent line's first word.
- **Smart Auto-Cut:** Detects silences and repeated bad takes via local VAD (`Silero-VAD`) + transcript similarity. A retake does not have to sit directly next to its abandoned take: a short interruption cue between them (≤900 ms and ≤2 words — "uh.", a cough blip) is hopped over and the earlier take still gets flagged, while long or wordy cues and speaker changes never break a pairing across. Silence-derived cuts keep a **guard rail**: each detected silence edge shrinks by 120 ms per side, and a silence too short to still leave a 100 ms cut after that trim is left intact, so a jumpy VAD boundary never clips the tail or lead-in of a neighbouring word. Cut spans that overlap or touch are folded into one chip by **Tidy Cuts** (toolbar or command palette, one `Ctrl/⌘+Z` to undo), keeping the strongest provenance in the run so a hand-painted cut is never relabelled as machine-detected; disabled and zero-length spans are left intact. The **Skip Cuts** counter and detection toasts report the *union* of enabled cuts, so a detected silence and a bad take covering the same milliseconds are counted once and the figure always matches what the Cut EDL / keep ranges actually remove instead of double-counting the overlap. Editing a cut's In/Out point in the cut inspector re-resolves the selection after the list re-sorts, so the strip keeps showing the span you just retimed. **Audio-only files** (podcasts, voice memos) jump-cut to a censor-preserving **M4A** export (`.mp3`/`.wav` also supported) with the same keep ranges and zero-leak-padded beeps — the Export sheet offers "Jump-Cut Audio" automatically when the media has no video stream. Every keep-range export (Cut EDL, cut FCPXML, censor report) *and* the FFmpeg jump-cut video/audio renders normalize the keep plan through one shared rule first — empty/reversed ranges dropped, ranges sorted, overlapping or touching ranges merged — so an unsorted or overlapping plan still yields well-formed output with contiguous record timecodes, no duplicate or zero-length clips, and no span concatenated twice. Every render path and NLE keep-plan file (jump-cut video *and* audio, burn-in redacted video, alpha-mask matte, censor report, Cut EDL, cut FCPXML) then applies one shared sub-frame floor — a keep range shorter than one video frame at the resolved export rate is dropped from all of them alike — so a sliver between two cuts can never survive in one export format and vanish in another (the EDL's one-frame OUT clamp can no longer inflate a sub-frame sliver into a clip the video never plays, nor can the FCPXML keep it at its exact milliseconds): one project, one timeline, whichever button is pressed. Applying cuts also remaps the transcript onto the compacted post-cut timeline (Rust writer and web previewer under one rule): a cut-straddling word whose surviving sliver cannot fit inside its segment's compressed window — e.g. a sub-80%-covered word running past the segment's surviving content — is dropped with the removed frames instead of resurfacing as a zero-length timing that karaoke highlight and beep-window narrowing must distrust.
- **1-Click Creator Exports:** `SRT`, WebVTT (`.vtt`), `ASS`, Final Cut Pro (`.fcpxml`), Premiere Pro / DaVinci Resolve (`.xml` / `.edl`), plain-text transcript (`.txt` — one `[HH:MM:SS] text` line per cue, with a whitespace-collapsed `Speaker: ` label when present), Markdown show notes (`.md` — `# Transcript` heading, one `` - `[HH:MM:SS]` `` bullet per cue with a bold **Speaker:** label when present), spreadsheet-friendly CSV (`.csv` — cells that would be parsed as a spreadsheet formula, i.e. a leading `=`, `+`, `-`, or `@` even behind spaces/tabs, are prefixed with a literal `'` so opening the file cannot execute a payload), machine-readable JSON with word-level ASR timestamps (`.json`), and CapCut-compatible exports. WebVTT also carries speaker labels as `<v Name>` voice spans on each cue's first line (unsafe speaker strings are dropped — one shared rule mirroring Rust `safe_vtt_voice` on both platforms and both the VTT/ASS importers: non-empty after trim, a 64-*code-point* cap, and no `<`/`>` and no Unicode control character, i.e. Rust `char::is_control()` = the full `\p{Cc}` set covering C0, DEL, **and the C1 range U+0080–U+009F** that a hand-rolled `\u0000-\u001f\u007f` check silently missed, so a speaker carrying e.g. NEL never previews a `<v>` span the Rust file writer then drops — and the speaker editor now repairs typed labels to the same rule at commit time (angle brackets and control characters stripped, trimmed, 64-code-point cap), so a label the app stores is always one the `<v>` span, the ASS `Name` field, and the JSON round-trip can carry), so a VTT export re-imports with its speakers intact, and its `language:` header is emitted from a whitespace-trimmed, BCP-47-validated locale in both the Rust file writer and the web previewer so the two never disagree on the header line, and the frame-based NLE formats keep a cue's speaker in their metadata (EDL clip name, Premiere/Resolve marker comment `Speaker: text`, FCPXML title name `Sub N — Speaker`) without ever altering the caption body. Every format emits cues **chronologically and renumbered**, skips blank lines, and never writes a zero-length cue — in the frame-based NLE formats (`.fcpxml`, Premiere/Resolve `.xml`, `.edl`) a title or marker is held for at least one whole frame at the resolved media rate on both platforms (a sub-1 fps VFR capture is held for its true multi-second frame, never a clamped 1 fps grid) and a subtitle track grows to fit it, so an out-of-order ASR pass or a sub-frame cue imports intact instead of arriving empty, out of sequence, or rejected. Frame-based NLE exports also keep the media's true frame rate instead of a nominal one: NTSC footage (23.976/29.97/59.94) declares pull-down semantics (Premiere/Resolve `<ntsc>TRUE</ntsc>` rate element, FCPXML `1001/…` frame duration), every frame index rounds to the nearest frame at the exact rate in both the Rust writers and the web previewer (an hour-long 29.97 timeline never drifts ~3.6 s or disagrees between platforms), low-frame-rate sources (a 15 fps screen recording) are timecoded at their real rate rather than clamped to 24, and FCPXML declares the media's own dimensions. Every XML writer and preview passes text through one escaping rule that drops each code point the XML 1.0 `Char` production cannot carry — the C0 controls besides tab/LF/CR (NUL, BEL, VT, FF, ESC, smuggled by an ANSI paste, a corrupted subtitle file, or a hand-edited project) and the XML noncharacters — in both the Rust writers and the web previewer, so one invisible byte can never make the whole FCPXML/Premiere document ill-formed (xmllint: `PCDATA invalid Char value` / `invalid character in attribute value`) and get the entire export rejected by Final Cut Pro or Premiere; the five entity escapes, tab/LF/CR, DEL, the C1 controls, and all legal Unicode stay byte-identical, and only the invisible illegals drop. Only genuine pull-down rates declare 1001 semantics on either platform: the NTSC classification window is tight enough (±0.01 fps) that true 24.000/30.000/60.000 fps media keeps its integer frame grid (`1/24s`, `<ntsc>FALSE</ntsc>`) instead of being stamped with a 0.1%-wrong pull-down grid. Caption exports (SRT, WebVTT, ASS) also run a **readability pass**: a cue taller than two lines of 42 characters is re-wrapped at word boundaries and split into consecutive cues with honest timings — the segment's ASR word timings when they map one-to-one onto its words, a proportional character-weight division otherwise — while cues that already fit (hand-broken captions, unbreakable long words) pass through byte-for-byte and a cue too short to give every part a millisecond stays whole, so a 150-character ASR line becomes several readable captions instead of a three-line tower, and every split part keeps its speaker span. Word splitting, line trimming, and word-timing matching use the same Unicode `White_Space` set as the Rust exporter's `split_whitespace`/`trim` on both platforms (including U+0085 NEL, which JS `\s` misses, and excluding U+FEFF, which JS `\s` wrongly splits on), pinned by unit tests whose goldens were captured from the Rust `split_cues_for_readability` itself — so the preview never shows a different cue list than the file that gets written. The plain-text, Markdown, CSV, and JSON previews likewise normalize each speaker and text line with that same `White_Space` set rather than JS `\s` (which drops a leading U+FEFF BOM but keeps a U+0085 NEL — the inverse of the written file), so they preview the bytes the Rust writers save. The frame-based NLE previews (`.fcpxml`, Premiere/Resolve `.xml`, `.edl`) and the WebVTT `<v>` voice span likewise trim and collapse those same speaker/text fields with that set, so a BOM-led label survives the preview exactly as the saved file carries it and a stray NEL is trimmed away rather than reaching a marker comment, clip name, or `<v>` span. The ASS preview likewise emits the file writer's full 23-field `[V4+ Styles]` block (including the Outline/Shadow widths the style editor exposes), sanitizes the font name the same way (control chars stripped, 64-*code-point* cap, blank → `Inter`, `,{} ` → spaces with no run collapsing), and falls back to the default palette on malformed colors — never to black — so a style tweak can never preview a different header than the written file. The export sheet's live preview windows long renders to the first 400 lines and labels the collapsed tail (`312 of 5,904 lines`), so an hour-long transcript neither floods the sheet with thousands of DOM rows nor hides that the file it writes on Save/Copy is complete.

### Pillar 2: Visual Privacy Shield (Video)
- **License Plate Redaction:** Detects both 1-line car plates and 2-line motorbike plates, including motion blur, night glare, and oblique street-vlog angles.
- **Face Blur + Creator Whitelist:** Blurs all bystander faces automatically while letting the user click **"Keep Unblurred"** on their own (or co-host's) face via local face Re-ID embeddings (`SFace` / `MobileFaceNet`). The tracker refuses to re-associate a face whose identity embedding disagrees with the track it would join (cosine gate), so a bystander stepping into the creator's spot mid-occlusion spawns its own track instead of polluting the whitelist-scored track mean and leaking unblurred.
- **On-Screen PII & QR Redaction (Screen-Recording Mode):** Detects emails, phone numbers, home addresses, bank/ID numbers, provider API keys (`sk-...`, Stripe `sk_live_`/`rk_live_`/`pk_live_`, GitHub `ghp_`-family & `github_pat_`, `AIza`, `AKIA`, Slack `xox*`/`xapp-`, Hugging Face `hf_` — the same shape set the spoken-PII flagger and scrubber share), PEM private-key blocks, JWTs, bearer credentials (`Bearer …` with a token-length value), plaintext password/secret assignments (masked fields ignored), credential-bearing DB connection strings, chat pop-ups, and QR codes. A digit run glued into a longer alphanumeric token (`SKU9876543210123`, `x+14155550132`) is an order/part reference, never a spoken number, so it is never flagged — the same embedded-token rule the spoken flagger applies — while whitespace- or punctuation-delimited numbers still are. A leading OS clock / log timestamp (`2026-11-30 14:22`) exempts only itself, so a card number or ID displayed beside a timestamp is still flagged instead of escaping on the line's behalf.
- **Smooth Tracking & Zero-Leak Padding:** Pure-Rust `ByteTrack` / Kalman Filter tracking across frames with **+10% spatial margin** and **±3 frames temporal padding** so no sensitive frame flashes unblurred. Duplicate same-frame detections are collapsed by confidence-ordered NMS (`nms_iou_thresh`, 0.60) before association, so one plate or face detected twice in a frame never spawns a twin track (duplicate chips, double blur, a redundant "Blur all" target); different kinds never suppress each other. An object the detector loses past the recovery window and then re-finds shortly after (~1 s, overlapping its held box) **rejoins its original track** instead of forking a twin — the same identity gate applies, so a bystander stepping into a retired creator's spot still spawns its own track — keeping one chip, one blur toggle, and one whitelist click per object. A track the detector drops (brief occlusion, motion blur, a turned face) holds its last confirmed box for the whole ~1 s recovery window the tracker keeps it alive, so those frames export redacted instead of leaking unblurred and flickering the mask back on recovery.
- **Flexible Export:** Fast GPU burn-in (Gaussian blur, pixelate, solid mask via `wgpu`) or non-destructive transparent alpha-mask overlay / keyframed XML for Premiere, Final Cut, and DaVinci Resolve. Keyframed redaction XML is **cut-aware** like every other export path: with the "Apply jump cuts" toggle on, each track's keyframes are remapped onto the post-cut timeline — surviving keyframes shift by the removed time before them, a keyframe inside a removed span projects to the nearer surviving boundary (or the right boundary when the cut reaches t=0, always in post-cut time), colliding projections collapse to one keyframe keeping the higher confidence, a track whose every keyframe falls inside cuts is dropped (its object only exists on deleted frames), and the exported sequence/clip lengths shrink by the total removed time — so the NLE overlay blurs the frames the jump-cut video actually keeps instead of drifting across the jump. The transparent alpha-mask `.mov` is cut-aware through the same rule: with the toggle on, a mask frame is written only for source frames the jump-cut export keeps (start-inclusive, end-exclusive half-open spans), one matte frame per surviving video frame at the same fps — never longer than the trimmed MP4 it composites onto.
- **Orientation-Aware Redaction Kernels:** the adaptive Gaussian radius and mosaic block size scale with the frame's *longest side*, so a portrait 9:16 clip (TikTok/Reels/Shorts) redacts as strongly as the same-class landscape frame — a 1080×1920 clip gets the 1920-class kernels, not a weaker width-only radius — and the CPU fallback and GPU paths stay in lockstep on portrait frames.
- **Timeline Retime:** Privacy track bars on the Shield lanes drag along the timeline to shift a whole track (frame-snapped with magnetic scrubbing, stopped at t=0 and the media end — clamped against the *temporally* first/last keyframe, so a track restored out of order can never be dragged into a negative frame index the store refuses to save — one `Ctrl/⌘+Z` to undo) while a plain click still selects and seeks.
- **Bulk Blur Sweep:** One-click **Blur all** re-enables blur on every flagged track not currently blurred and **Disarm all** clears the blur in bulk — each a single undoable step from the Shield inspector or command palette, never overriding Creator-Whitelisted faces or "Not PII" dismissals.
- **Flag Navigation (`G` / `⇧G`, palette):** jump the playhead and selection to the nearest shield track that still speaks privacy — forward or backward, stopping with a toast at either end (no wrap) — the Shield-side mirror of the spoken-PII `P` / `⇧P` skip, so a QR code or PII crop that flashes for a few frames in a long screen recording is one press away. Dismissed "Not PII" rows and whitelisted faces are never jumped to, a flagged track whose blur is switched off still counts, and the Shield panel opens on the selected track.
- **Opt-In False-Positive Reports ("Report FP"):** a shield track the user believes was wrongly flagged can be reported as a vision hard negative from the inspector: the desktop shell crops the track's most confident keyframe's box (padded +10% like the live redaction), caps it to the wire contract's 256px edge bound locally (aspect-preserving, dependency-free PNG), and uploads it through the presigned `POST /v1/telemetry/vision-negatives` slot. Every gate is enforced before a byte leaves the machine — the persisted telemetry opt-in, a configured `TINYCUT_API_BASE_URL`, and the project's NDA privacy lock — and the report never changes local redaction state ("Not PII" remains the local dismissal).

### Pillar 3: Spoken PII Auto-Beep (Audio + Text Synergy)
- Leverages word-level timestamps from the transcript to automatically flag spoken phone numbers, addresses, or sensitive names. Pasted secret leaks are flagged too — JWT tokens (`API Key`), PEM private-key blocks, plaintext credential assignments (`password=…`), and connection strings with `user:pass@` userinfo (`Sensitive`) — the same categories the on-device scrubber redacts, checked before the email shape so a credential-bearing connection string is never mislabeled `Email`; the API-key toggle governs them. `Bearer …` credentials are labeled `API Key` too — classified exactly like the on-screen shield's occurrence scan (a non-alphanumeric boundary, 8+ characters left on the line, every occurrence judged on its own), a shape the conservative scrubber deliberately leaves intact rather than redact prose-adjacent text. Spoken email addresses are caught both written (`user@domain`) and spoken word by word (`john dot doe at gmail dot com`, underscore-joined variants, and a read-aloud local glued to a literal-dot domain like `john dot doe at gmail.com` or `contact at info.tinycut.dev`), with a known-TLD guard against false positives. Numeric detection covers Vietnamese trunk-prefixed numbers and the Phase-1 English shapes — NANP (US/Canada, incl. `1-800` toll-free), UK, AU & NZ mobile/landline, and `+1`/`+44`/`+61`/`+64`/`+84` dial-ins — plus 13-19 digit payment cards passing a Luhn checksum as `Card #`, while other 9+ digit spans (CCCD, bank) stay labeled `ID / Number`. Numbers dictated digit by digit are caught too — ASR writes them as words (`zero nine one two triple four five six seven eight nine`, `double oh`, `plus one four one five …`) — collapsed to digits and labeled by the same phone / card / ID rules; when a cue carries several dictated numbers, the longest one leads, and a number whose category is switched off (e.g. Phone #) is skipped rather than ending the scan, so disabling one detector can never export a *different* spoken number in the same cue un-beeped. A written number glued into a longer alphanumeric token (`SKU9876543210123`, `REF4155550132`) is a part or order reference, never a spoken number, so it is never flagged — while numbers surrounded by whitespace or punctuation still are, in both the label and the beep-window narrowing. Allows 1-click beep/mute redaction at exact timestamps — per line (`B`), or every still-unarmed flagged line at once ("Beep all"), with a one-click "Disarm all" reversal that un-arms every armed PII line in a single undoable step, so matches found after transcription do not need row-by-row arming. An armed beep/mute and any manual PII label transfer when the line is split (`S`, palette, inspector scissors — both halves stay redacted) or merged, so re-editing a flagged line never silently un-redacts it.
- **Zero-Leak Censor Padding:** every beep/mute window grows ±150 ms past its bounds and touching windows coalesce, so a spoken phone or card number cannot leak its first or last phoneme. Applied at the single FFmpeg filtergraph choke point, covering both redacted and Smart Auto-Cut exports, and quoted in the export sheet's Zero-Leak summary.
- **Word-Level Window Narrowing:** when an armed cue's ASR word timings map one-to-one onto its text, the censor window narrows to the words the matched PII actually occupies (written numbers, spoken digit dictation, written *or* spoken word-by-word emails, API keys, credential leaks) instead of the whole cue — "so anyway, my number is 0912 345 678, give me a call" beeps only the number, and a cue carrying *two* dictated numbers — or a spoken email next to a written number, or a pasted JWT next to a trailing `password=…` — gets a span for **every** match, so no detected PII is ever narrowed away unbeeped. Lines without usable timings, a token/word-count mismatch, a touched token whose text no longer matches the word its slot describes (edits that both drop and add tokens — clean a filler, then replace one word with two — can restore the count while shifting the pairing; the comparison is case-insensitive so a capitalized line still narrows), a PII word whose own timing is untrusted (missing, non-finite, or zero-length — narrowing around it would beep *near* the sensitive word and export it un-beeped), or no mappable match keep the whole-cue window, and any **manual Spoken PII override** (a flagged missed PII, or a manual beep on a dismissed line) also keeps the whole-cue window — the detector's span map cannot locate user-asserted PII, so narrowing a manually flagged line could export the flagged word un-beeped next to a beeped machine match — and the ±150 ms zero-leak padding grows the narrowed window too; the Censor Report shows the same narrowed windows.
- **Censor Report (.md):** the export sheet's "Censor Report (.md)" button exports a Markdown audit of exactly which audio will be beeped or muted — the same Zero-Leak-padded, coalesced windows the FFmpeg filtergraph applies, with per-window timings, duration, mode, and totals. Cut-aware: when Smart Auto-Cut spans remove audio, windows swallowed entirely by a cut are dropped, windows straddling a cut boundary are clipped to the surviving keep ranges, and every printed timestamp is placed on the exported media's **post-cut timeline** (the keep ranges concatenated back to back, the same compaction the jump-cut render applies), so a window is listed at the moment it is actually audible in the exported file — never at a source time the cut already removed — and a note names the coordinate system, how many windows were dropped or clipped, and how much armed audio the cuts removed. Deliberately timings-only: the report never re-prints transcript text, so it is safe to share as redaction proof.
- **Flag Navigation (`P` / `⇧P`, palette):** jump the playhead and selection to the nearest line that still speaks PII aloud — forward or backward, stopping with a toast at either end (no wrap) — so every flagged cue can be reviewed, armed (`B`), or previewed (`Enter`) in turn instead of hunting for red dots on the timeline. Dismissed false positives are never jumped to; armed lines remain valid review targets. Both directions select the neighbour by **timing, never by list position** — a subtitle-line reorder (`moveTranscriptSegment`, Alt+↑/↓) keeps a moved line's own timings, so list order and time order are independent and forward navigation must not leap over a closer line just because a farther one leads the array (the Shield-side `findAdjacentShieldTrack` sort-by-start scan); ties on start time resolve to the line that leads the list, keeping the walk deterministic.

---

## 3. Client Architecture (Rust-Focused, 6 Platforms)

90%+ of application logic lives in pure Rust crates inside a single Cargo workspace, paired with a thin cross-platform UI shell.

### Cargo Workspace Layout
```text
tinycut/
├── crates/
│   ├── core-domain/       # Shared structs (optional specta derives), InferenceBackend trait, & v1 wire protocol
│   ├── model-hub/         # Default MIT/Apache-2.0 lightweight model downloader, SHA-256 verifier & local cache integrity sweep
│   ├── media-engine/      # Streaming frame decode/encode, self-pruning preview proxy cache, disk-cached waveform peaks, smart proxy builder
│   ├── ai-audio/          # whisper-rs (GGML ASR) + Silero-VAD (ort ONNX) + extensible SubtitleFixer trait
│   ├── vision-shield/     # Streaming ONNX Runtime (ort) detectors + PP-OCR + ByteTrack/Kalman tracker
│   ├── gpu-compositor/    # wgpu shaders (Gaussian blur, pixelate, solid mask) with buffer reuse + CPU fallback
│   ├── export-engine/     # SRT, WebVTT, ASS, FCPXML, Premiere XML, DaVinci EDL, plain text, CSV, JSON, Alpha Mask
│   ├── local-store/       # SQLite (rusqlite) for projects, glossary, face whitelists, offline queue
│   └── sync-client/       # On-device PII scrubber, NDA guard, feature-gated Cloud Boost & telemetry client
└── apps/
    ├── ui-web/            # SolidJS + Vite + TypeScript frontend (type-safe bindings via tauri-specta)
    └── ui-shell/          # Tauri v2 native desktop host (macOS, Win, Linux); mobile shells use UniFFI + SwiftUI/Compose
```

### FFmpeg Toolchain (`media-engine`)

- **Configurable & diagnosable:** `ffmpeg` / `ffprobe` resolve from `TINYCUT_FFMPEG_BIN` / `TINYCUT_FFPROBE_BIN` when set (trimmed; empty falls back to the bare PATH name), else from PATH. A missing binary fails every media operation with install-or-configure instructions naming the override — never a bare `os error 2` — and `FfmpegMediaExtractor::toolchain_status()` reports resolution plus each version banner for diagnostics.
- **Non-interactive by contract:** every one-shot `ffmpeg` call leads with `-nostdin` and every batch `ffmpeg`/`ffprobe` call gets `/dev/null` stdin, so a tool spawned from a terminal can never block on an interactive prompt or swallow the user's keystrokes; the frame-pipe writer keeps its stdin as the frame feed.
- **A failed probe is never read as silence:** whether an export keeps its audio track — jump-cut **and** burn-in/redacted `FrameVideoWriter` paths alike — rides a strict `ffprobe` presence check that distinguishes a *confirmed* absent audio stream (silent file → silent video export, or refusal of an audio export) from a probe that could not run (missing `ffprobe`, unreadable file) — the latter refuses the export with an actionable error naming `TINYCUT_FFPROBE_BIN`, so a video-with-audio can never be silently exported without its audio.
- **Burn-in exports are always CFR:** the burn-in frame stream normalizes the decode to constant frame rate at all times — the media ref's fps when usable, else a fresh `avg/r_frame_rate` probe of the container, else the shared 30 fps fallback — and hands the writer that exact rate, so a workspace ref with an unprobed rate (`fps: 0`) can never export at the wrong speed (a 25 fps source coming out 1.2× long), place jump-cut keep decisions against the wrong clock, or drift out of sync with the ms-trimmed audio. Every frame-index consumer — the burn-in stream, the alpha-mask matte export, and the cut-EDL timecodes — resolves that rate through the one `resolve_export_fps` rule, so a matte can never be written at a bare 30 fps beside a probed 25 fps burn-in (20% overlay drift) for the same unprobed ref. Any container-declared rate above a 240 fps sanity cap is treated as unknown at ingest, at export-probe time, and — because a MediaRef does not have to come from a probe — at the point of use where the rate actually drives `-vf fps=`: a mistagged `avg_frame_rate` (e.g. a VFR capture tagged `90000/1`) falls through to the next-best reading instead of synthesizing an unbounded frame count that never finishes, and `resolve_export_fps` re-applies the same cap to the ref's own fps, so a hand-edited or mistagged project file (`fps: 90000`, which the web importer accepts verbatim behind a bare `> 0` check) reads as unknown and falls through to a fresh container probe — recovering the true rate when the container is sane — instead of winning verbatim and re-arming that bomb on every later export. Ref-supplied *pixels* get the same defence at both decode choke points — the burn-in export stream and the sampled Privacy-Shield scan stream share one guard: the rawvideo pipe carries no header, so the frame stream cross-checks the ref's width/height against the one container reading that stamps refs (display-matrix rotation and attached-pic skipping included) and refuses with an actionable `re-import` error when they disagree — a hand-edited, stale, or same-path-replaced ref can no longer silently shear every frame after the first into a garbled export that still reports success, nor feed the Privacy Shield a distorted scan — the scan stream's `scale=` filter would otherwise stretch the decode to the ref's declared aspect and the detectors would lose recall on exactly the shapes they exist to catch (a missed face is an unblurred face) — while an unrunnable ffprobe reads as unknown and never breaks a flow whose ref is fine. The live-UI twin `safeFrameRate` re-applies the same cap, so a mistagged `fps: 90000` project (the importer accepts any positive rate verbatim) previews on the 30 fps fallback instead of a 90,000 fps grid no export ever runs — a keyframe pinned from the preview can no longer land 3600× past its intended exported frame (the face it guards never redacted), and the SMPTE readout counts and labels one resolved rate. The rule also drives the two consumers that were still forking on an unprobed ref: the Privacy Shield scan resolves the clock *before* sampling and decodes through a ref stamped with it, so keyframe `frame_index` values land on the export clock instead of a 6 fps sampled-frame counter (which redacted at ~1/5 speed past the first second — a privacy leak), and the frame-timecode exporters (redaction & subtitle FCPXML / Premiere XML, cut FCPXML) timecode at the resolved rate instead of a bare 30 fps beside a probed-rate burn-in. The sub-frame sliver floor — now one shared rule (`apply_keep_range_frame_floor`: normalize, then drop ranges under `ceil(1000 / fps)` ms, applied by the jump-cut video *and* audio exports, the burn-in and alpha-mask writers, and the censor report alike, each resolving the rate through the same chain) — and the single-frame extractor behind whitelist-face registration and hard-negative crops ride that same rule too: an unprobed ref can no longer accept sub-frame keep plans that a probed one refuses (empty video segments or audio-only slivers instead of a clean refusal), nor seek a registration/crop frame at a bare 30 fps clock that lands on the wrong frame of the clip.
- **No partial exports:** a burned-in video or alpha-mask writer (`FrameVideoWriter`) removes its half-written output file whenever the export fails (encoder error, non-zero exit) or is abandoned before `finish()` — a truncated clip never sits under the filename the user picked for a good one. An encoder that died before touching the path leaves any pre-existing file intact. Text exports (SRT/VTT/ASS, NLE formats, censor report, redaction XML, glossary/project files) write the same way: bytes land in a sibling temp file and one rename replaces the target, so a failed write never truncates the picked filename and a previous export survives until the full replacement is ready.

### Unified Inference Abstraction (`core-domain`)
```rust
#[async_trait::async_trait]
pub trait InferenceBackend: Send + Sync {
    async fn transcribe(&self, media: &MediaRef, glossary: &[String]) -> DomainResult<Transcript>;
    async fn fix_subtitles(&self, raw: &Transcript, glossary: &[String]) -> DomainResult<Transcript>;
    async fn detect_privacy(&self, media: &MediaRef, cfg: &ShieldConfig) -> DomainResult<Vec<RedactionTrack>>;
}
```
- `LocalBackend`: Runs consolidated 2-runtime local inference (`whisper-rs` GGML + `ort` ONNX Runtime) plus deterministic Personal Glossary post-processing. The deterministic subtitle fixer's filler cleanup mirrors the web client's filler pack: punctuation-tolerant word fillers (`uh`/`um`/`er` + Vietnamese — so `Um.` / `(uh)` / `ừm…` all count), the `kiểu như` / `thì là` phrase pack under the same whitespace/end lookahead, a trailing filler hands its sentence punctuation back (`"We shipped it, um."` → `"We shipped it."`), and a cue made only of fillers is kept intact rather than emptied. Its capitalization mirrors the web client's `capitalizeLineText` too — the line's *true* first letter is raised (a dash or quote opening hands the capital to the first real letter, `"— hello"` → `"— Hello"`), camelCase brands (`iPhone`, `eBay`) and digit-first lines (`1080p footage`) are left untouched even when the glossary does not list them, and a case-sensitive glossary term at the line start still short-circuits the pass, so the offline fixer never rewrites a brand spelling the web preview preserves.
- `CloudBoostBackend` *(feature `cloud-boost`)*: Builds a lightweight smart proxy (48kbps Opus audio or 720p@10–15fps video — never raw 4K source files), uploads to a presigned ephemeral URL, streams SSE progress, and returns identical domain structs to render locally at native 4K 60fps via `wgpu`.
- **Bounded, self-recovering Cloud Boost stream (`SseStreamLimits`):** the `/v1/jobs/{id}/stream` reader is driven by a remote server, so it is capped at 4 MiB per unfinished SSE frame, 4,096 payload frames per job (`:` heartbeats are free), and 120 s of total silence. A wedged or runaway job fails with an actionable error instead of growing the client's heap or hanging the Studio; override via `CloudBoostBackend::with_sse_limits`. A network chunk boundary landing mid-`\r\n` never splits a frame: the trailing `\r` is held until the next chunk proves whether it was a lone CR or half a CRLF, so an `event:` line can never be cut away from its `data:` line (which used to silently swallow `error` frames and multi-`data:` payloads).
- **Dropped-stream recovery:** a transient stream drop (silence, transport error, or a close without the result) no longer kills the job — the client reads the `GET /v1/jobs/{id}` snapshot and reconnects within a bounded attempt budget (3 by default, with a 1 s backoff), announcing the reconnect through the progress channel. A snapshot already reading `succeeded` skips the reconnect entirely: the payload is stored server-side, so the client recovers it with one `GET /v1/jobs/{id}/result` read instead of gambling the budget on a frame that may never replay — and a backend that cannot serve the stored result still falls back to the ordinary reconnect. A snapshot reporting `failed` ends the job immediately with the server's own error text; protocol violations (runaway frames, a rejected stream request) stay fatal and never retry.
- **Handshake retry on the server's invitation:** `POST /v1/jobs/cloud-boost` and the presigned proxy `PUT` repeat within a bounded budget (3 attempts, 1 s backoff; `with_create_job_retry`) when the rejection is retryable per the `/v1` contract — `service_unavailable` or a 5xx that never spoke `/v1` — or when the connection failed before any HTTP answer arrived (a reset, refused, or timed-out handshake is the same "nothing recorded" blip, and the idempotent `PUT` simply re-takes the bytes). Every other rejection (`validation_failed`, any 4xx) stays fatal on the first answer, so a refused request is never repeated. The same budget covers the hard-negative upload handshake (`POST /v1/telemetry/vision-negatives` + presigned `PUT`; `DEFAULT_HARD_NEGATIVE_ATTEMPTS`/`DEFAULT_HARD_NEGATIVE_RETRY_BACKOFF`), so a user-confirmed false-positive report cannot die on one transient blip — a truncated `201` body repeats too, asking for a fresh slot rather than failing the report.

### Studio Session Persistence

- **Cached waveform rendering:** timeline waveform peaks are persisted as one small JSON row per media file (next to the preview proxies), stamped with the file's size and mtime, so reopening a project is a disk read instead of a full ffmpeg audio decode; a replaced clip or a different bucket count invalidates the row automatically and cache writes never fail an extraction. Peaks are normalized against the 98th percentile of the bucket peaks, not the single loudest bucket: one mic click or clipped sample saturates its own bar at the top instead of flattening the whole lane, and cache rows are versioned so an old global-maximum row is never re-served under the new scale.
- **Free up space — preview cache purge:** *Settings → General & Workspace* reports the on-disk preview proxy cache footprint (`preview_cache_usage`) and clears every cached proxy and orphaned temp file on demand (`clear_preview_cache` → `purge_preview_proxy_cache`). Finished waveform rows (a few KB each) survive the purge on purpose; proxies rebuild automatically on next open, and an empty cache reads as "already empty", never a failure.
- **Recent list is edit-ordered:** every workspace autosave bumps the project's recency stamp in the same transaction, so the recently-used list leads with the project you last *edited*, not the one last *created*; a workspace save whose project row is already gone never resurrects a library entry.
- **Resume Last Session:** the project opened most recently is recorded as a resume pointer in the persisted Studio settings (`studio_settings`), so a restart reopens that workspace — transcript, cuts, shield tracks, and spoken-PII arms — instead of the demo. Toggle off in *Settings → General & Workspace* to always cold-start on the demo.
- **No stale-pointer resurrection:** a pointer to a project the library no longer knows about is reported once ("no longer in the library") and then dropped; a project library that failed to load is treated as *unknown*, never *missing*, so a transient store read cannot discard a good pointer. The bundled demo never becomes a pointer.
- **Autosave survives a failed write:** autosave is scheduled by the store, not by an effect keyed on the dirty flag, so one transient SQLite error no longer disables it for the rest of the session. Failures retry on a bounded ladder (1.5 s → 4 s → 10 s); the user is told twice, not once per retry, and the store's own error text is quoted in the give-up notice instead of a generic guess.
- **An unreadable stored workspace is never silently replaced:** a project whose saved workspace fails to load on open (corrupt row, transient store error) opens an empty workspace *and says so* — the stored copy stays on disk untouched, and autosave, save retries, and the project-switch flush refuse to overwrite that row until a manual save (`Ctrl/⌘+S`) replaces it on purpose, so one bad read can no longer destroy recoverable edits.
- **No save is claimed that did not happen:** a write snapshots the workspace, then awaits the store. Edits landing during that await bump a save generation, so the unsaved flag is only cleared when the bytes on disk really match memory. The toolbar save pill renders one resolver's copy — tone, label, tooltip, and accessible name — and stays inert in a storeless browser demo rather than showing "Saved".
- **A switch never silently drops unsaved edits:** switching projects first flushes the pending edits to disk. When that flush does not fully persist — the load guard is holding an unreadable row back, the store just refused the write, or newer edits landed mid-write — the switch is *blocked* instead: nothing is mutated, a warning names both projects, and the toast carries a one-click **Save & switch** (manual save, then the switch the request wanted); success toasts only appear once the project actually changed. Deleting the current project clears the unsaved flag before switching, so the flush never re-saves — resurrecting — the row that was just deleted.
- **A bit-rotted row never locks out the library:** a project row that cannot be decoded (corrupt UUID, wrong-typed column) is skipped by `list_projects` instead of failing the whole read, so every healthy project still loads; `count_unreadable_project_rows` reports how many rows the Studio cannot show. The same stance covers the glossary — `all_entries` / `list_preferred_terms` skip undecodable rows (`count_unreadable_glossary_rows` reports them) so one bad row can never block subtitle cleanup or the glossary UI — and the face whitelist (see Pillar 2).
- **Rename project:** *project menu → Rename project…* edits the title inline (Enter commits, Esc cancels); whitespace is collapsed, overlong titles are capped, and an empty title keeps the old name. The new title updates the recent-projects list and seeds every export filename.
- **Duplicate project:** each recent-project row carries a **Duplicate** action that copies the library row *and* its saved workspace (transcript, cuts, shield tracks, beeps) under a fresh id in one atomic store transaction, named `"<title> (copy)"` — stepping to `"(copy 2)"`, `"(copy 3)"`… while names collide and always capped at the rename limit — and listed directly below its source, so an edited take can be compared or re-cut without touching the original.
- **Undoable project delete:** removing a project snapshots its saved workspace *before* the delete, and the removal toast carries a one-click **Restore** that re-inserts the project row and workspace (transcript, cuts, shield tracks, beeps) at its original position in the recent list — a project id already back in the list is never duplicated, and a workspace write that fails still leaves the project restored with a warning instead of losing both.
- **Portable project file (export / import):** every recent-project row carries an **Export** action that writes the library row *and* its saved workspace (transcript, cuts, shield tracks, beeps) as one versioned `tinycut-project` JSON file — text only, media bytes never included — and **Import…** in the Recent Projects header reads one back on any machine. An import always lands under a **fresh project id** (the same file imports twice; a file can never collide with a local row), the title is normalized like a rename, and every field is sanitized: a foreign `format` or a newer schema `version` is refused with a clear message, an unusable workspace falls back to defaults, and files over the 32 MiB cap are refused before parsing. The workspace is then checked row by row against the exact schema the store persists (a segment needs a UUID id and whole-millisecond timings; a track a whole-number id, a known kind, and keyframes with a frame index and a finite box (sorted back into temporal order, so an out-of-order file still previews exactly like it exports); a cut span whole-millisecond timings), so a hand-edited or older-schema row is dropped with a note instead of making the whole workspace save fail or leaving the imported project unreadable on next open.

### Studio Undo History

- **Named Undo / Redo:** every undoable edit snapshots a short action name ("Blur every privacy track", "Retime cut span"), so the toast, the toolbar tooltip and the command palette all say what `Ctrl/⌘+Z` is about to take back instead of an anonymous "last edit". The Undo / Redo buttons resolve their accessible name and tooltip from the step at the top of their own stack, so they also state how many steps are left in that direction.
- **Edit History panel (`Ctrl/⌘+Shift+H`, toolbar clock button, or "Show edit history…" in the palette):** the whole recorded session in one list — oldest step first, the live workspace marked mid-list as `You are here` — so ten edits back is one click instead of ten presses and ten toasts. Each row names the edit it stands for and how far the click travels (`back 3` / `ahead 1`, with the equivalent gesture count in its tooltip); Arrow keys walk the rows and focus opens on the nearest row that can actually move. A jump is **never destructive**: every state it walks over is parked on the stack it belongs to under its own name, so Undo / Redo keep working from wherever you land, and the toast says how far it travelled and how to come back. The planner is generic over the snapshot type and shares one loader with Undo / Redo, so a jump restores the transcript, shield tracks, cut spans and beep marks together rather than only some of them.

### Command Palette (`⌘K`)

- **Recent-first ordering:** every command you run is remembered (persisted in Studio settings, newest first, capped at 12), and the next time the palette opens those commands lead in a **Recent** section (up to 6, stale ids skipped) instead of hiding behind a search. While typing, a recent command gets a small decaying ranking bonus, so a familiar command beats an equally-good stranger — recency reorders matches, it never invents one, and the text match still decides.

### Toast Notifications

- **One-click reversal:** a toast whose text promises a history gesture ("… — Ctrl/⌘+Z to undo") carries an **Undo** / **Redo** button for exactly that gesture — every bulk cleanup, deletion, beep or history step can be reversed from the notification itself, and a promise backed by an empty stack never renders a dead button.
- **Pausable auto-dismiss:** a notification lingers longest when it asks for action — errors 8 s, warnings 6 s, info/success 4 s — and its countdown **freezes while the pointer rests on the toast or one of its controls holds keyboard focus**, resuming on leave, so a long error is never dismissed mid-read (WCAG 2.2.1 *Timing Adjustable*). Holds are tracked per toast, so moving between stacked toasts never flickers the pause back on, a toast that leaves the stack releases its hold with it, and a quiet "Auto-dismiss paused" cue appears only while something is held.

### Platform Hardware & Memory Matrix
- **Hardware Acceleration:**
  - macOS / iOS / iPadOS → **Metal** & **CoreML** (audio/video via AVFoundation)
  - Windows → **CUDA** / **DirectML** / **Vulkan** (DX12 for `wgpu`)
  - Linux → **CUDA** / **Vulkan**
  - Android → **Vulkan** / **NNAPI** / CPU NEON (video via MediaExtractor/MediaCodec)
- **Tiered Memory Profiles (Critical for iOS/Android):**
  - *Desktop:* `Whisper` + `Qwen GGUF` + ONNX Vision models.
  - *Mobile (strict <2.5GB RAM budget):* **Sequential model swapping** — load one model at a time and drop/free it before loading the next stage.

---

## 4. Open Client-Server Wire Contract (`v1`)

Defined in `crates/core-domain/src/protocol.rs`. The client talks to any server configured via `TINYCUT_API_BASE_URL` (or official hosted defaults when enabled):

| Endpoint | Request / Response DTO | Purpose |
| :--- | :--- | :--- |
| `GET /health` | `200 OK` | Liveness check |
| `GET /v1/version` | `ServerVersionInfo` | Version probe: the `/v1` protocol version the backend speaks, for a compatibility check before any job or telemetry call |
| `GET /v1/models/manifest` | `ModelManifest` | Versioned local model catalog URLs + SHA-256 checksums, with an operator's promoted model releases merged in (see below) |
| `POST /v1/jobs/cloud-boost` | `CreateCloudBoostJobRequest` → `CreateCloudBoostJobResponse` | Request ephemeral proxy upload slot + `job_id`; carries `ANONYMOUS_CLIENT_ID_HEADER` when the caller's identity is known, so erasure can cancel in-flight work |
| `GET /v1/jobs/{job_id}/stream` | SSE `JobProgressEvent` + final JSON | Stream progress and final `Transcript` / `Vec<RedactionTrack>` |
| `GET /v1/jobs/{job_id}` | `CloudBoostJobStatus` | Point-in-time status snapshot for a job the client is not (or no longer) streaming |
| `GET /v1/jobs/{job_id}/result` | `CloudBoostJobResult` | Retrieve the stored payload of a **finished** job without reopening the SSE stream |
| `DELETE /v1/jobs/{job_id}` | `CloudBoostJobCancellation` | Cancel one queued/processing job and its ephemeral proxy; proves ownership via `ANONYMOUS_CLIENT_ID_HEADER` when the job was created with one |
| `POST /v1/telemetry/text-diffs` | `TextDiffTelemetryBatch` → `202` `TelemetryIngestReceipt` | Strictly opt-in, locally PII-scrubbed subtitle diffs (≤ `MAX_CORRECTIONS_PER_BATCH` per batch) |
| `POST /v1/telemetry/label-corrections` | `LabelCorrectionTelemetryBatch` → `202` `TelemetryIngestReceipt` | Strictly opt-in, locally PII-scrubbed manual label corrections across all features (missing labels, false positives, reclassifications, bound adjustments) (≤ `MAX_CORRECTIONS_PER_BATCH` per batch) |
| `POST /v1/telemetry/vision-negatives` | `VisionHardNegativeRequest` → `VisionHardNegativeUploadResponse` | Strictly opt-in false-positive crops (`<= 256x256px`) |
| `DELETE /v1/telemetry/me` | `200 OK` → `TelemetryErasureResponse` | One-click erasure of all data tied to `anonymous_client_id`, including cancellation of that identity's in-flight Cloud Boost jobs |

Every row above answers a rejection with the shared failure envelope described below rather than a
bare status. These details are worth pinning because they surprise:

- **A correction batch reports how much was stored.** Both correction POSTs answer `202` with a
  `TelemetryIngestReceipt` — `{ "accepted": u64 }` — not an opaque acknowledgement. The offline
  queue drain therefore deletes exactly the `accepted` rows the server confirms (clamped to the
  rows actually sent, in send order) and keeps the unconfirmed tail queued for the next sync,
  reported in `last_flush_failures` — a backend that deduplicates or trims says so, and those
  rows are never deleted on the strength of the status code alone.
  `TelemetryClient::submit_text_diff_batch_receipt` /
  `submit_label_correction_batch_receipt` return `None` when a backend answered success without
  that shape, which a caller must read as *accepted, count unknown* and never as `0`.
- **A batch is bounded, and over-limit is refused whole.** `MAX_CORRECTIONS_PER_BATCH` (500)
  corrections is the most one `POST /v1/telemetry/*` request may carry. A larger batch is rejected
  entirely with `validation_failed` and `details.reason = batch_too_large` (`details.count` and
  `details.limit` name the numbers) — it is never trimmed and accepted, and `validation_failed` is
  not retryable. An offline queue that outgrew the bound must therefore be drained in wire-sized
  steps: `split_text_diff_batch` / `split_label_correction_batch` cut one batch into that many
  requests, preserving correction order and the caller's identity and model metadata.
- **Each row is bounded too, and a refused row never poisons its group.** Every free-text field of
  a correction (`raw_asr`, `llm_draft`, `user_final`, `machine_text`, `user_text`) fits
  `MAX_TELEMETRY_TEXT_CHARS` (4,000 **characters**, not bytes), a `created_at_unix` stamp sits
  within `CLOCK_SKEW_TOLERANCE_SECS` (300 s) of the server's clock, and a text-diff `user_final`
  must be non-empty — a correction with no final text is unusable training signal, and the backend
  refuses the **whole batch** over it with `validation_failed` (`golden::ERROR_USER_FINAL_EMPTY`),
  naming `details.field` / `details.index` (and `details.limit` for the length bound),
  non-retryably.
- **The batch's own metadata is bounded too, because the server copies it onto every row.**
  `MAX_TELEMETRY_METADATA_CHARS` (128) fits `app_version`, `asr_model_version`, `llm_model_version`,
  `model_version`, and `MAX_AUDIO_CLIP_REF_CHARS` (256) fits an `EditDiff::audio_clip_ref` handle —
  wider because it is a client's own opaque pointer, not free text. `MAX_TELEMETRY_LABEL_CHARS`
  (128) fits the labels a classifier is trained on: `machine_label`, `user_label`, `rejected_label`.
  `locale` and `content_domain` deliberately carry **no** bound — they hold an application's own
  vocabulary, and the request body's own ceiling is the bound that fits them. All of them render
  through one published predicate (`telemetry_field_violation`) and the whole-batch refusal
  `golden::ERROR_TELEMETRY_METADATA_TOO_LONG`, with `details.field` naming the wire name and
  `details.index` present only for a row field. `text_diff_metadata_violations` /
  `label_correction_metadata_violations` / `vision_hard_negative_metadata_violations` apply them to
  a whole batch, and `tinycut-sync-client` runs the same predicates before a request leaves the
  device: an oversized `app_version` is one build string, but the refusal is whole-batch and
  non-retryable, so it would otherwise wedge the offline queue's flush group until the app was
  rebuilt.
- **The stamp is the row's own, and the clock rule is asymmetric on purpose.** Every correction row
  carries its own `created_at_unix` in Unix seconds, taken where the edit happens — not where the
  queue is flushed. Telemetry only leaves the device on an explicit *Sync now*, so a batch can hold
  rows edited hours apart, and a backend that stamped at ingest would date training rows by the
  moment somebody happened to sync; `text_corrections_quality_idx` orders "newest first" by that
  column, so the difference is not cosmetic. Both correction kinds are judged by the one published
  window through `telemetry_stamp_violation`, which returns a named
  `TelemetryStampViolation::{TooOld, TooFarInFuture}` rather than a boolean, so a backend and a
  client name the same defect the same way (`golden::ERROR_TEXT_DIFF_STAMP_TOO_OLD` /
  `…_TOO_FAR_IN_FUTURE` pin the bytes). The asymmetry: a `LabelCorrectionFeedback` has always
  carried a stamp, so `0` there is still `validation_failed`; a text diff stamped `0` is *unstamped*
  — what a queue built before the field existed holds, decoded through `#[serde(default)]` — and
  stays sendable so an already-deployed client's queue never stops syncing on upgrade. The client therefore quarantines before sending
  (`quarantine_text_diff_batch` / `quarantine_label_correction_batch` in `tinycut-sync-client`):
  a Studio flush holds unsendable rows in the queue — never deletes them — still uploads the
  healthy rows of the group, and reports the stuck rows by queue id, distinguishing "your clock is
  wrong" (a device problem; fix the clock, then sync), "a queued row has no final text" (a
  deleted-cue edit the server can never accept) from "a field is too long".
- **The telemetry contracts publish their field names, so a backend binds its schema instead of
  guessing.** The size bounds above say how *big* a field may get; `TEXT_DIFF_BATCH_WIRE_FIELDS` /
  `TEXT_DIFF_ROW_WIRE_FIELDS`, `LABEL_CORRECTION_BATCH_WIRE_FIELDS` /
  `LABEL_CORRECTION_ROW_WIRE_FIELDS`, and `VISION_HARD_NEGATIVE_WIRE_FIELDS` say which fields exist
  at all, in serde's own spellings. Both halves matter for the same reason: `202 {"accepted": n}` is
  a claim that *n* rows were kept, so a row a backend accepts, counts, and then has nowhere to put
  is a training row the flywheel loses in silence — nothing is wrong in a way a test on either side
  alone can see. Two lists per correction endpoint because the two land in different places: the
  batch fields are shared by one upload and are copied onto every row at ingest, the row fields are
  per-correction. `EditType`, `FeatureArea` and `CorrectionKind` publish `ALL` / `as_str` /
  `from_wire` for the same reason — they are `rename_all = "snake_case"`, so their wire spellings
  are a rule rather than something the source states, and a backend writing a SQL `CHECK` from a
  guessed spelling stores rows the client can no longer read back. `serde_wire_field_names` walks a
  real serialization and answers with the keys it emitted, so neither side has to trust a
  hand-copied list: the client's tests pin every constant to serde's output, and a backend's
  persistence tests read the columns it owes off the same function. Note also that an absent
  `Option` is still a key — none of these DTOs `skip_serializing_if`, which is what lets a column
  be `NULL` and the round-trip close.
- **The Cloud Boost handshake publishes its bounds.** `MAX_PROXY_BYTES` (512 MiB),
  `MAX_MEDIA_DURATION_MS` (6 h), `MAX_GLOSSARY_TERMS` (64) and `MAX_GLOSSARY_TERM_CHARS` (64)
  are contract constants rather than one deployment's private. The client refuses a job over any
  of them *before* encoding the smart proxy — a proxy build is minutes of work, and the server's
  `validation_failed` is certain — and the official control plane enforces exactly these numbers
  by re-exporting them, with `tinycut-cloud`'s parity tests failing if either side restates a
  private literal instead.
- **The Cloud Boost handshake also publishes its floors.** `cloud_boost_request_violation` refuses
  the five fields a compatible backend rejects when *absent* rather than too large: blank `locale`,
  zero `media_duration_ms` (an unreadable probe), zero `proxy_size_bytes` (an empty proxy build),
  blank `proxy_content_type`, and a blank `glossary_terms` entry (named by `details.index`). Each
  refusal has a stable `reason`, a golden body (`golden::ERROR_CLOUD_BOOST_*`), and runs at the
  same pre-encode gate as the ceilings — in the control plane's order, locale → duration → proxy
  size → content type → glossary — so an empty-field refusal lands locally instead of after the
  minutes-long encode and upload were paid for.
- **The privacy config has a published envelope.** `CreateCloudBoostJobRequest.shield_config` was
  the last Cloud Boost input the contract carried with no bound at all, and the only one through
  which a client can ask a backend to protect a frame *less* carefully. It now has
  `MAX_SPATIAL_PADDING_RATIO` (1.0) and `MAX_TEMPORAL_PADDING_FRAMES` (30), applied by the
  published predicate `shield_config_violation`, plus a named `no_detector_enabled` refusal for a
  `detect_privacy` job with every detector switched off.

  Both bounds are **ceilings, never floors**: `0.0` padding is a deliberate creator choice (the
  Studio's steppers reach it) and stays legal, while a value no redactor could have meant — a
  non-finite, negative, or frame-erasing margin — is refused. That value is reachable in practice,
  not theoretical: `shield_config` is stored in the project and re-read from an untrusted
  `tinycut-project` file on import, where a hand-edited `1e30` decodes as `f32` without complaint.
  The client refuses it at the same pre-encode gate as the other Cloud Boost bounds, so the
  refusal arrives before the minutes-long proxy build rather than as a `validation_failed`. The
  refusal names the field as `shield_config.spatial_padding_ratio` / `shield_config.temporal_padding_frames`
  in `details.field`, and `ERROR_SHIELD_TEMPORAL_PADDING_OVER_CEILING` is the golden body a
  compatible backend answers it with.
- **The Cloud Boost job has published parameters.** Three fields of the create handshake describe
  *what the caller wants done* rather than what the proxy is — `locale`, `glossary_terms` and
  `shield_config` — and until now the contract said nothing about what a backend owed them. They now
  have a name and a shape: `CloudBoostJobParameters` (wire keys pinned by
  `CLOUD_BOOST_JOB_PARAMETERS_WIRE_FIELDS`, golden bodies `golden::CLOUD_BOOST_JOB_PARAMETERS` and
  `golden::CLOUD_BOOST_JOB_PARAMETERS_MINIMAL`), built from a request by
  `CloudBoostJobParameters::from_create_request`. A backend that cannot serve a locale, a glossary,
  or a shield must refuse the job at create time; silently accepting a parameter and inferring with
  its own default is a contract violation, because the transcript's `locale` is what the client
  displays and what the next local run compares against. `locale` is always carried; the other two
  are `#[serde(default)]`, so an older client's body still reads.

  The parameters are **caller data, not routing metadata** — `glossary_terms` holds the user's own
  words verbatim — so a backend delivers them to the worker holding a lease and nowhere else. A
  replicated dispatch queue entry, a progress frame, and the `GET /v1/jobs/{id}` snapshot all stay
  free of them; only the authenticated claim channel carries the envelope.
- **A queue flush isolates groups.** The Studio flushes queued rows as one batch per
  (locale, content-domain) group, and each group is attempted independently: a group the server
  rejects keeps its rows queued and is named in `TelemetryStatus::last_flush_failures` (surfaced
  in the sync toast), while the healthy groups still drain in the same flush — one poisoned group
  can never block the rest. Only the local precondition failures (opt-in off, no endpoint,
  store error) fail the command outright.

- **Erasure is idempotent and reports a receipt.** A second `DELETE /v1/telemetry/me` for the same
  id succeeds with `erased: false, records_deleted: 0, objects_purged: 0` instead of `404`, so a
  client that retries an erasure it never saw confirmed cannot wedge. The body is a
  `TelemetryErasureResponse` receipt — `{ "erased": bool, "records_deleted": u64,
  "objects_purged": u64 }` — not `204 No Content`. `objects_purged` counts ephemeral media
  (uploaded Cloud Boost proxies, staged hard-negative crops) deleted with the rows, and is read as
  `0` when a backend omits it, so a server implementing only the first two fields stays
  compatible. `TelemetryClient::erase_my_telemetry_receipt` returns `None` for a server that
  answered success without the receipt body, which a caller must report as "accepted" rather than
  as "0 records". The erasure also reaches in-flight work: a Cloud Boost job created with the
  identity header is cancelled from the dispatch queue and failed server-side, so the caller's
  SSE stream closes with an `error` frame instead of a worker infering on a proxy that was just
  erased; a job created without the header keeps the historical capability-only behaviour and is
  left alone.
- **The anonymous identity has a published shape.** `anonymous_client_id` is the *only* identity
  the open contract carries — it keys telemetry, scopes `DELETE /v1/telemetry/me`, and owns a
  Cloud Boost job — and a compatible backend bounds it: at most `MAX_ANONYMOUS_CLIENT_ID_CHARS`
  (128) characters after trimming, and only ASCII letters, digits, `-`, `_`, `.` and `:`. The rule
  is published because its consequence lands on the client: an id over the bound, or carrying one
  character outside the charset, earns a non-retryable `validation_failed` on **every**
  identity-carrying endpoint — `golden::ERROR_ANONYMOUS_ID_TOO_LONG` /
  `golden::ERROR_ANONYMOUS_ID_ILLEGAL_CHARACTER` pin those bodies byte-for-byte — so a client
  whose persisted id was corrupted locally must be able to tell that from a server fault and
  regenerate the id, rather than failing every sync cycle forever against an opaque refusal.
  `anonymous_client_id_violation` is the published check to run before presenting an id, and the
  official control plane enforces exactly these numbers by re-exporting them, with
  `tinycut-cloud`'s parity tests failing if either side restates a private literal instead.
- **`/v1/jobs/{job_id}/stream` validates the id before looking it up.** A non-UUID `job_id` is
  `validation_failed` (`400`), not `job_not_found` (`404`); only a well-formed but unknown id is
  `404`.
- **`GET /v1/jobs/{job_id}` is the recoverable companion to the stream.** When the SSE feed drops,
  the app restarts mid-job, or a job was started on another device, the client polls this
  endpoint with the `job_id` it already holds and reads a `CloudBoostJobStatus` (`status`,
  `stage`, `percent`, `message`, and an `error` that is `null` until the job fails) instead of
  re-running the job. It answers the same failure envelope as every other `/v1` row.
- **The result of a finished job is retrievable without the stream.** The SSE feed is the only
  channel that ever carried a payload, and the snapshot above stops at *"succeeded"* — it says
  nothing about *what* succeeded. `GET /v1/jobs/{job_id}/result` is the missing half of recovery:
  it answers a `CloudBoostJobResult` — `{ "job_id": uuid, "task": task, "result": <payload> }` —
  carrying the worker's stored payload verbatim, a `Transcript` for `transcribe` / `fix_subtitles`
  and a `Vec<RedactionTrack>` for `detect_privacy`. Without it a lost `result` frame means
  re-running the job and paying for the GPU work and the upload twice, and the situations that lose
  a frame are ordinary rather than exotic: a connection that drops right after the worker finished,
  an app restart mid-job, a job started on another device, or a self-hosted backend whose payload
  exceeds the client's own `SseStreamLimits::max_frame_bytes` (the client treats an oversized frame
  as fatal rather than growing its heap to accommodate it). `CloudBoostBackend::fetch_job_result::<T>`
  reads it and decodes `T`.

  The envelope names the `task` beside the payload on purpose. A transcript and a track list are both
  JSON, and a misrouted one would otherwise decode into an empty timeline instead of an error, so
  `CloudBoostJobResult::matches_task_payload` checks the payload against the task it claims, and the
  `job_id` is checked against the one asked for — a caching proxy answering with somebody else's
  payload must never reach a timeline.

  Only a **succeeded** job has a payload, and the refusals are ordinary envelope rows rather than a
  decode failure: a malformed id is `validation_failed` (`400`, the same rule the stream applies), a
  well-formed but unknown id is `job_not_found` (`404`), and a job still `queued` / `processing` — or
  one that `failed`, so there is nothing to serve — is `conflict` (`409`) with `details.status`
  naming where it actually got to. A client therefore reads "not available yet" through the same
  path as every other rejection.
- **One job can be cancelled without erasing the account.** `DELETE /v1/jobs/{job_id}` is the
  lifecycle's missing verb, and its absence had a cost: the only cancellation `/v1` offered was
  `DELETE /v1/telemetry/me`, which deletes *every* telemetry row for the identity and retires the
  id — so a user who abandoned one job could not stop just that job without destroying their opt-in
  history, and the alternatives were all worse. A job left running is still claimed by a GPU worker
  and inferred on a proxy the user gave up on; its ephemeral smart proxy sits in the service's temp
  bucket until the retention failsafe fires, well past the moment the user believed their media was
  deleted; and the caller's own UI keeps showing a job it has no way to stop. The endpoint names
  **one** job, leaves telemetry untouched, and answers a `CloudBoostJobCancellation` —
  `{ "job_id": uuid, "status": <state>, "proxy_purged": bool }` — instead of a bare `204`, so a
  client can assert the stop happened rather than trust a status code. `proxy_purged` is read
  through `#[serde(default)]`, so a backend that cannot yet report it stays compatible exactly as
  `objects_purged` does on the erasure receipt; `false` means *unknown*, never *the media survived*.

  Cancelling is destructive, so the `job_id` is **not** the whole capability here — unlike the read
  paths, where the unguessable UUIDv4 is. A `job_id` leaks easily (logs, `stream_path`, SSE frames,
  error envelopes), and a stranger holding one must not be able to stop somebody else's paid GPU
  work and delete their upload. So when a job was created with `ANONYMOUS_CLIENT_ID_HEADER` — the
  normal case — the cancel must present the **same** id: `anonymous_client_id_mismatch`
  (`400`, `golden::ERROR_JOB_CANCEL_NOT_OWNER`) for a different one,
  `missing_anonymous_client_id` (`400`, `golden::ERROR_JOB_CANCEL_IDENTITY_REQUIRED`) for none. A
  job created without the header has no recorded owner and keeps the historical capability-only
  rule, because there is no identity to contradict. Note the mismatch body deliberately does not
  echo the rejected id back: an error page is the worst place to repeat a secret-adjacent value.

  A job that already finished is `conflict` (`409`) with `details.status` naming the state it
  actually reached (`golden::ERROR_JOB_CANCEL_ALREADY_FINISHED`) — the mirror image of the result
  endpoint's refusal, and for the same reason: cancelling a `succeeded` job would discard a payload
  the caller paid for, so read it from `GET /v1/jobs/{job_id}/result` instead, and a `failed` job
  has nothing left to stop. All three are non-retryable. `CloudBoostBackend::cancel_job` returns
  `Ok(None)` when a backend accepted the cancel but answered without the receipt shape —
  *cancelled, details unknown*, and never a reason to retry — and refuses a receipt whose `job_id`
  is not the one asked for.
- **A served catalog may carry promoted releases, and a promotion only lands if it replaces its
  slot.** `GET /v1/models/manifest` answers with the pinned default catalog (`default_model_manifest`,
  mirrored by every open client build) plus whatever a backend's operator has promoted. The mapping
  from a backend's release registry onto that catalog is part of this contract, because the two
  vocabularies do not line up: the registry names a checkpoint by *training task*
  (`ModelReleaseTask`: `asr`, `subtitle_fixer_llm`, `vision_shield`) while the catalog names it by the
  *slot a device loads* (`ModelType`: `asr`, `text_fixer`, …), and the registry's `tier`
  (`ModelReleaseTier`) says only whether weights are published for on-device download (`local`) or back
  the GPU workers (`cloud`) — it carries no mobile/desktop information. `merge_model_releases` is the
  published rule: a release **replaces** the catalog entry for its slot **in place** (the client's own
  merge reads the first artifact for a slot, so appending one would leave every device on the built-in
  weights while the registry reported the promotion live), an empty or zero field never clobbers the
  value it replaces (a blank `sha256` must not switch digest verification off, and a `size_bytes` of `0`
  means "unknown", not "empty"), the device tier always comes from the catalog — and the client's own
  merge enforces that too, so a manifest that skipped the published merge (a self-hosted backend, a
  hand-written cache file) cannot move a slot between device classes either — and `cloud`-tier
  releases are never served to a client at all.
- **Every manifest door runs the one published artifact-safety rule.** `validate_model_manifest`
  (`tinycut-core-domain`) refuses a catalog or OTA manifest carrying an artifact whose
  `download_url` is not `https://` or loopback-only `http://` (`is_safe_model_download_url` — no
  userinfo, no smuggled whitespace), or whose `sha256` is neither empty ("unpinned") nor exactly
  64 hex characters. The rule is applied by **every** fetch path — the model-hub downloader (its
  redirect policy included), the locally cached `manifest.json` merge, and `CloudBoostBackend`'s
  `GET /v1/models/manifest` — so no path can be the one that lets a manifest through the others
  would have refused.

  The rule is published twice, and a backend must enforce the half that fits its door. A **fetch**
  path wants the boolean `is_safe_model_download_url`: refuse and move on. A door that *writes* a
  URL — a release registry validating a candidate promotion — wants
  `model_artifact_url_violation`, which answers the same question and returns a named
  `ModelArtifactUrlViolation` (`empty`, `whitespace`, `missing_scheme`, `userinfo`, `missing_host`,
  `scheme_not_allowed`, `insecure_http_host`) carrying the wire field `MODEL_FIELD_DOWNLOAD_URL`
  (`models[].download_url`) and a `description()`. The two faces are one predicate, so they cannot
  disagree, and the reason this matters is that a private look-alike rule fails in **both**
  directions at once: one that forgets the userinfo case accepts a URL every client then refuses —
  and since `validate_model_manifest` refuses the *whole* catalog over a single bad artifact, one
  such row takes the model catalog down for every device while the registry still reports the
  promotion live — while one that demands *more* than the contract (an https-only rule) turns a
  contract-legal self-hosted model server on loopback into a dead end an operator cannot fix.

  A backend that refuses a candidate release URL answers with the golden body
  `ERROR_MODEL_DOWNLOAD_URL_UNSAFE`, and the field it names there is the contract's
  `MODEL_FIELD_DOWNLOAD_URL` (`models[].download_url`) — **not** the column its own registry stores
  the URL in. Both doors enforce one rule, so both must name it the same way: a registry reporting
  `r2_download_url` beside a manifest path reporting `models[].download_url` leaves an operator and
  a client pointing at two spellings of one defect — and because the fetch-side rule refuses the
  *entire* catalog over a single artifact, that mismatch costs every device its model catalog while
  the registry still reports the promotion live. `details.reason` carries the named
  `ModelArtifactUrlViolation` identifier so an alert rule can group on it, and every variant owns a
  distinct one (`ModelArtifactUrlViolation::ALL` enumerates them).
- **The protocol version is negotiable, not assumed.** `GET /v1/version` answers a
  `ServerVersionInfo` — `{ "protocol_version": "v1" }` — and the same value rides in the
  `x-tinycut-protocol-version` response header (`PROTOCOL_VERSION_HEADER`). A client that has never
  talked to a backend — a fresh install, a self-hosted server, or one whose `TINYCUT_API_BASE_URL`
  just changed — probes it with `CloudBoostBackend::server_version` / `is_protocol_compatible` and
  refuses a backend that does not speak exactly `PROTOCOL_VERSION`, instead of letting every later
  call fail with a confusing per-endpoint error. A version is an exact tag, not a range: a `v2`
  backend reads as incompatible to a `v1` client. The probe is unauthenticated and answers the
  shared failure envelope like every other row.
- **The version header is enforced, not just published.** A backend stamps
  `x-tinycut-protocol-version` on ordinary responses, and every Cloud Boost call checks it: an
  explicit foreign version refuses the job-creation handshake, the SSE stream and the
  `GET /v1/jobs/{job_id}` recovery poll with one clear error — before the response body is parsed
  or a smart proxy is uploaded — and is never retried. An absent, empty, or exactly-`v1` header
  stays compatible, so a stripping proxy never wedges jobs (`protocol_version_mismatch`).

  The recovery poll is gated for the same reason as the handshake, and the reason is stronger
  there: it is the call a client makes precisely when it is reading a job it did not start, and
  the reconnect loop treats a snapshot it cannot read as "reconnecting cannot help either". A
  `v2` backend answering with a differently-shaped snapshot would therefore surface as an opaque
  *invalid job status JSON* — the very confusion the gate exists to prevent — reported as though
  the stream had merely dropped.
- **The compatibility gate is one click away in the Studio.** *Settings → Privacy Firewall → Check connection* runs the `GET /v1/version` probe on demand and reports a `BackendConnectionReport` — the version the backend speaks, the tag this build implements, whether they match, and the probe latency. A reachable-but-foreign backend is a **warning verdict, never a failed check** (the backend is up; it just speaks a version this build refuses, and the toast says jobs and telemetry would be refused); only an unreachable or non-contract endpoint fails, quoting the server's own refusal. The verdict is computed by `BackendConnectionReport::from_version_info` and turned into the toast line by `describeBackendConnection`, so shell and UI cannot drift on what "incompatible" means.

### Failure envelope

Every non-success response from any `/v1` endpoint — of the official Cloud Boost service or of a
self-hosted server — carries the same body, typed as `ApiErrorEnvelope` / `ApiErrorBody`:

```json
{ "error": { "code": "service_unavailable", "message": "cloud boost is at capacity; try again shortly", "details": null } }
```

- **`code`** is a stable, snake_case identifier the client may branch on. `tinycut-core-domain`
  pins the reference set as `ERROR_CODE_*` constants: `validation_failed`, `malformed_json`,
  `payload_too_large`, `unsupported_media_type`, `missing_anonymous_client_id`,
  `anonymous_client_id_mismatch`, `unauthorized`, `job_not_found`, `not_found`, `conflict`,
  `service_unavailable`, `internal_error`. A server may add codes; an older client must still
  decode the envelope, so unknown fields and unknown codes are ignored rather than rejected.
- **`message`** is human-readable and must never carry PII, media bytes, or credentials.
- **`details`** is optional structured context whose schema the server owns (`limit_bytes`,
  `job_id`, `path`, …), read through `ApiErrorBody::detail(key)`.
- **Retryability** is part of the contract: `ApiErrorBody::is_retryable()` is `true` only for
  `service_unavailable`, the one code that means "nothing was recorded, repeat me". Every other
  code — and any code this build has never seen — is **not** retryable, so a client never turns one
  rejected request into a hammering loop.

`tinycut-sync-client` decodes that envelope on every failed call and quotes `code` and `message` in
the error it returns (`ServerRejection`), so a refusal reads *"cloud boost is at capacity; try again
shortly [service_unavailable, HTTP 503]"* rather than an opaque *"returned HTTP 503"*. A response
that is not the envelope at all — a load balancer's HTML `502`, an object store's XML `AccessDenied`
on a presigned `PUT` — degrades to the synthesized code `http_<status>`, still retryable when the
status is a 5xx. Failed response bodies are read only up to `MAX_ERROR_BODY_BYTES`, so a peer
cannot spend the client's memory with a hostile error page. **Successful JSON reads are bounded
the same way:** the OTA manifest (`MAX_MANIFEST_BYTES`, 1 MiB), the job-status snapshot
(`MAX_JOB_STATUS_BYTES`, 256 KiB), and the stored job result (the stream's own
`SseStreamLimits::max_frame_bytes` — a payload too large to have arrived as an SSE frame was
never deliverable) each refuse a runaway body with an actionable error: a `Content-Length` over
the cap is refused before the body is read, and a body that grows past the cap mid-stream aborts
the read instead of being buffered whole.

Bodyless requests (`DELETE /v1/telemetry/me`) name the caller with the
`ANONYMOUS_CLIENT_ID_HEADER` (`x-tinycut-anonymous-client-id`) constant, which is likewise part of
the published contract rather than a server private. `POST /v1/jobs/cloud-boost` carries the same
header when the caller's identity is known (`CloudBoostBackend::with_anonymous_client_id`), so the
control plane can attribute the job and cancel it on erasure; without it the job is
capability-only, identified by its `job_id` alone.

---

## 5. Client Privacy Guarantees (Hard Rules)

1. **Default = 100% Offline & Private.** Zero telemetry without explicit opt-in.
2. **Per-Project "NDA / Private" Lock:** Enforced in Rust (`Project::allow_cloud_or_telemetry`) — blocks both Cloud Boost and telemetry for embargoed/client projects.
3. **Compile-Time Strip Option:** `tinycut-sync-client` gates Cloud Boost (`cloud-boost`) and telemetry batching (`telemetry`) behind Cargo features so air-gapped builds can disable them completely.
4. **On-Device PII Scrubbing:** Emails, URLs, provider API keys (the shared shape set: `sk-...`, Stripe `sk_live_`/`rk_live_`/`pk_live_`, GitHub `ghp_`-family & `github_pat_`, `AIza`, `AKIA`, Slack `xox*`/`xapp-`, length-guarded `hf_`), and long numeric sequences (phone/bank/ID numbers) are redacted locally before any opt-in text diff is queued. The scrubber covers the same leak categories as the screen classifier — PEM private-key blocks (collapsed whole, including a truncated paste with no `END` marker), compact JWTs, plaintext credential assignments in every punctuation form — `password=…`, `password: …`, and the glued-colon log/config shape `password:hunter2` / `api_key:sk-…` the on-screen classifier already flags — with masked placeholders untouched, connection strings with `user:pass@` userinfo, numbers dictated digit by digit (`zero nine one two triple four …`, `double oh`), and email addresses read word by word (`john dot doe at gmail dot com`, underscore-joined variants, and a read-aloud local glued to a literal-dot domain like `john dot doe at gmail.com`) — each collapsed the same way the detector reads them, behind the same known-TLD guard — so a secret typed *or spoken* into a subtitle never leaves the device either. The Rust (`scrub_pii`) and TypeScript (`scrubPiiLocal`) scrubbers are two independent implementations of this one contract, pinned together by a committed cross-language parity fixture (`crates/sync-client/tests/fixtures/scrub_parity_*`, read by both test suites): an 119-entry adversarial ASR-shaped corpus with a generated golden snapshot, so a change absorbed by only one side fails its own suite instead of shipping a disagreement between what the preview shows scrubbed and what leaves the device. The `hf_` length floor (20+ characters total, 17+ after the prefix) is part of that same contract: the spoken-PII detector (`PROVIDER_SECRET_PREFIX_PATTERN`), the screen classifier (`has_secret_token`), and both scrubbers all count an `hf_` token only at this floor, so a 19-character identifier like `hf_model_checkpoint` is never offered for beeping as an "API Key" while a real-length token still is — a boundary test in each implementation pins the floor. The `AIza`/`AKIA` prefixes carry the same floor at 16+ characters total (12+ past the prefix), because they collide with ordinary words like the surname “Aizawa”: those words are left intact in the preview and telemetry, while a real 20-character AWS access key id or 39-character Google API key still redacts — a boundary test in each implementation pins this floor too.
5. **Explicit Offline Queue Sync:** Opt-in telemetry (text diffs, label corrections) queues locally and only leaves the device on an explicit "Sync now" against a configured `TINYCUT_API_BASE_URL`; queued rows are deleted only after the server accepts each batch and survive any failure for retry. Each queue is capped at 1,000 rows with FIFO eviction of the oldest, so an un-flushed opt-in queue cannot grow the local database without bound. Before upload, a group's rows are quarantined against the published per-row bounds and the remainder is split into **wire-sized batches** (the `≤ MAX_CORRECTIONS_PER_BATCH` row bound *and* the request byte ceiling), each POST deleting only its own accepted rows — a group that outgrew a bound drains in windows instead of wedging on a whole-batch `413`/refusal that the client would otherwise resubmit on every "Sync now" forever.
6. **One-Click Right-to-Erasure:** "Erase My Data" in the Privacy Firewall card wipes the local half unconditionally — every queued text diff and label correction, the opt-in switch, and the stored `anonymous_client_id` (retired, so a later opt-in cannot be linked back to the erased rows). Only then does it ask the configured endpoint to erase that id via `DELETE /v1/telemetry/me`; an unreachable or rejecting server is reported as a warning and never blocks or hides the local wipe.
7. **Commercial-Safe Default Weights:** Every default local model in `core-domain` uses MIT or Apache-2.0 licenses.

---

## 6. Client Roadmap

- **v0.1 — Desktop MVP (macOS, Windows, Linux):** English-first local subtitles + Personal Glossary + 1-click Privacy Shield (Plates + Faces + Creator Whitelist) + streaming media/GPU burn-in + Tauri v2 / SolidJS TypeScript (`tauri-specta`) Studio UI.
- **v0.2 — Cloud Boost Client & OTA Model Manifests:** Wire `CloudBoostBackend` HTTP/SSE transport, Smart Proxy Offloading, and signed manifest model updates against the `v1` protocol. **Refresh catalog** (*Settings → Models*, `refresh_model_manifest`) pulls `GET /v1/models/manifest` from the configured `TINYCUT_API_BASE_URL` through the same published artifact-safety validation the downloader applies and caches it atomically as `manifest.json`, so every download path — single-model, companion bundles, and *Download all defaults* — and the model sheet's install rows all read one merged catalog: the backend's promoted releases onto the built-in pins, with no path honouring the built-in digest alone and calling a manifest-fresh cache stale (or reporting the pre-promotion version/sha beside a `Digest OK` sweep row); a refused refresh (no endpoint, unreachable or unsafe catalog) never touches a previously cached manifest, and with no cached manifest the pinned defaults stay authoritative. A cached weights file is only reused when its SHA-256 still matches the digest the catalog/manifest pins — a download cut short or a bit-rotted cache is re-fetched instead of failing later as an opaque model-load error — and Studio's model sheet can sweep the whole cache on demand (`verify_model_integrity`), labelling each row *Digest OK / Corrupt / Unpinned* with one-click **Repair**. Model downloads ride out a flaky network — transport errors, HTTP 429/5xx, and bodies cut mid-stream retry with bounded backoff (3 attempts; a wrong digest is never retried), and a retry **resumes from the bytes already on disk** via an HTTP `Range` request: a `.part` file left by a crashed run is adopted (once quiet ≥30 s, so a live download is never touched) and completed instead of restarted, a server that ignores the range answers `200` and the file restarts cleanly, and a server that *rejects* the resume with `416 Range Not Satisfiable` — a partial a crashed run left at or past the end of the file it now serves — is answered by discarding that partial and restarting from zero within the same bounded retries, instead of re-adopting the rejected file on every later attempt until the user deletes it by hand, and a resumed download still fails unless the whole file matches the catalog's SHA-256. `.part` files orphaned beyond the 6 h stale window are reclaimed from the cache before each download, and a download is refused up front when the models volume cannot hold the catalogued file plus a 64 MiB headroom — an actionable error naming the directory and `TINYCUT_MODELS_DIR` instead of a mid-stream write failure (best-effort: an unreadable volume falls through to the download itself).
- **v0.3 — Mobile Expansion (iOS, iPadOS, Android):** Thin native SwiftUI & Jetpack Compose shells over the Rust core (`UniFFI`), native AVFoundation / MediaExtractor bindings, and strict single-model-in-RAM swapping.
- **v0.4 — Pro Integrations:** Screen-Recording PII detector (`PP-OCRv4` + NER/Regex), Spoken PII Auto-Beep, and non-destructive transparent alpha-mask / keyframed XML export for FCP, Premiere, and DaVinci Resolve.

### Country-by-Country Audience Rollout
- **Phase 1 (Launch — English-First Global):** `en-US`, `en-GB`, `en-AU`, `en-CA` — English Whisper ASR + Personal Glossary, global car/street plate redaction, bystander face blur, screen-recording PII, and spoken PII auto-beep.
- **Phase 2 (East & Southeast Asia):** `vi-VN` (Vietnam), `ja-JP` (Japan), `ko-KR` (South Korea) — bilingual code-switching, 2-line motorbike plates, regional phone/ID PII patterns, and IME-safe subtitle editing.
- **Phase 3 (Europe & LATAM):** `es-ES` / `es-419`, `fr-FR`, `de-DE`, `pt-BR` — regional plate formats, EU/LATAM PII patterns, and localized subtitle typography.
