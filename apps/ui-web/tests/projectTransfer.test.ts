import assert from "node:assert/strict";
import test from "node:test";
import type {
  Project,
  ProjectWorkspaceState,
  Transcript,
} from "../src/bindings.ts";
import {
  PROJECT_TRANSFER_FORMAT,
  PROJECT_TRANSFER_MAX_BYTES,
  PROJECT_TRANSFER_VERSION,
  buildProjectTransfer,
  planProjectTransferImport,
  projectTransferFilename,
} from "../src/domainExt.ts";

function makeProject(id: string, title: string): Project {
  return {
    id,
    title,
    media: {
      id: `media-${id}`,
      path: `/tmp/${id}.mp4`,
      duration_ms: 60_000,
      width: 1920,
      height: 1080,
      fps: 30,
    },
    is_nda_private: false,
    inference_mode: "local",
    locale: "en-US",
    content_domain: "creator",
  } as Project;
}

function makeWorkspace(projectId: string): ProjectWorkspaceState {
  const transcript: Transcript = {
    locale: "en-US",
    asr_model_version: "whisper-small",
    llm_model_version: "qwen-3b",
    segments: [
      {
        id: "aaaaaaaa-1111-4111-8111-111111111111",
        start_ms: 0,
        end_ms: 2_000,
        raw_asr: "hello world",
        llm_draft: "Hello world.",
        text: "Hello world.",
        speaker: null,
        words: [],
      },
    ],
  };
  return {
    project_id: projectId,
    transcript,
    tracks: [],
    shield_config: {
      detect_plates: true,
      detect_faces: true,
      detect_screen_pii: true,
      detect_qr: true,
      blur_style: "pixelate",
      spatial_padding_ratio: 0.2,
      temporal_padding_frames: 5,
    },
    beeped_segment_ids: ["seg-1"],
    cut_spans: [
      {
        id: "cut-1",
        start_ms: 1_000,
        end_ms: 1_500,
        reason: "silence",
        enabled: true,
      },
    ],
    spoken_pii_overrides: [{ segment_id: "seg-1", pii_kind: "phone" }],
    manual_track_ids: [7],
  };
}

// ---------------------------------------------------------------------------
// Round trip
// ---------------------------------------------------------------------------

test("a project with its workspace round-trips through the transfer file", () => {
  const proj = makeProject("11111111-1111-1111-1111-aaaaaaaaaaaa", "Street Vlog");
  const workspace = makeWorkspace(proj.id);
  const raw = buildProjectTransfer(proj, workspace);
  const plan = planProjectTransferImport(raw, "22222222-2222-2222-2222-bbbbbbbbbbbb");
  assert.equal(plan.ok, true);
  assert.equal(plan.error, null);
  assert.deepEqual(plan.notes, []);
  const imported = plan.project!;
  // Fresh id: an imported file can never collide with a local row, and the
  // same file can be imported twice.
  assert.equal(imported.id, "22222222-2222-2222-2222-bbbbbbbbbbbb");
  assert.equal(imported.title, "Street Vlog");
  assert.equal(imported.media.path, "/tmp/11111111-1111-1111-1111-aaaaaaaaaaaa.mp4");
  assert.equal(imported.locale, "en-US");
  assert.equal(imported.content_domain, "creator");
  const ws = plan.workspace!;
  assert.ok(ws);
  // The workspace is remapped onto the fresh project id.
  assert.equal(ws.project_id, imported.id);
  assert.equal(ws.transcript.segments.length, 1);
  assert.equal(ws.transcript.segments[0].text, "Hello world.");
  assert.equal(ws.transcript.segments[0].id, "aaaaaaaa-1111-4111-8111-111111111111");
  assert.equal(ws.transcript.llm_model_version, "qwen-3b");
  assert.deepEqual(ws.beeped_segment_ids, ["seg-1"]);
  assert.deepEqual(ws.cut_spans, workspace.cut_spans);
  assert.deepEqual(ws.spoken_pii_overrides, [{ segment_id: "seg-1", pii_kind: "phone" }]);
  assert.deepEqual(ws.manual_track_ids, [7]);
  assert.equal(ws.shield_config.blur_style, "pixelate");
  assert.equal(ws.shield_config.temporal_padding_frames, 5);
});

test("a project without a workspace imports as a bare project row", () => {
  const raw = buildProjectTransfer(makeProject("p1", "Bare"), null);
  const plan = planProjectTransferImport(raw, "p2");
  assert.equal(plan.ok, true);
  assert.equal(plan.workspace, null);
  assert.equal(plan.notes.length, 1);
  assert.match(plan.notes[0], /no saved workspace/);
});

// ---------------------------------------------------------------------------
// Filename
// ---------------------------------------------------------------------------

test("projectTransferFilename slugs the title into a safe file name", () => {
  assert.equal(
    projectTransferFilename("Street Vlog 4K!"),
    "street-vlog-4k.tinycut-project.json"
  );
  assert.equal(projectTransferFilename("   "), "project.tinycut-project.json");
  assert.equal(
    projectTransferFilename("越南語 测试"),
    "project.tinycut-project.json"
  );
});

// ---------------------------------------------------------------------------
// Fatal refusals
// ---------------------------------------------------------------------------

test("a foreign JSON file is refused with a format message", () => {
  const raw = JSON.stringify({ format: "tinycut-glossary", version: 1, terms: [] });
  const plan = planProjectTransferImport(raw, "x");
  assert.equal(plan.ok, false);
  assert.match(plan.error ?? "", /not a TinyCut project file/);
});

test("a file from a newer schema version is refused, naming the version", () => {
  const raw = JSON.stringify({
    format: PROJECT_TRANSFER_FORMAT,
    version: PROJECT_TRANSFER_VERSION + 1,
    project: makeProject("p1", "Future"),
    workspace: null,
  });
  const plan = planProjectTransferImport(raw, "x");
  assert.equal(plan.ok, false);
  assert.match(plan.error ?? "", /newer TinyCut/);
  assert.match(plan.error ?? "", /v2/);
});

test("empty, malformed, and shapeless files are refused", () => {
  assert.match(planProjectTransferImport("", "x").error ?? "", /empty/);
  assert.match(planProjectTransferImport("{not json", "x").error ?? "", /not valid JSON/);
  assert.match(planProjectTransferImport("[1,2,3]", "x").error ?? "", /does not contain/);
  assert.match(
    planProjectTransferImport(JSON.stringify({ format: PROJECT_TRANSFER_FORMAT, version: 1 }), "x").error ?? "",
    /no project row/
  );
});

test("a project row without a media path is refused", () => {
  const raw = JSON.stringify({
    format: PROJECT_TRANSFER_FORMAT,
    version: 1,
    project: { ...makeProject("p1", "NoPath"), media: { ...makeProject("p1", "x").media, path: "  " } },
    workspace: null,
  });
  const plan = planProjectTransferImport(raw, "x");
  assert.equal(plan.ok, false);
  assert.match(plan.error ?? "", /no file path/);
});

test("an oversized file is refused by the byte cap", () => {
  const padded = JSON.stringify({
    format: PROJECT_TRANSFER_FORMAT,
    version: 1,
    project: makeProject("p1", "Big"),
    workspace: null,
    padding: "x".repeat(PROJECT_TRANSFER_MAX_BYTES),
  });
  const plan = planProjectTransferImport(padded, "x");
  assert.equal(plan.ok, false);
  assert.match(plan.error ?? "", /32 MiB/);
});

// ---------------------------------------------------------------------------
// Sanitization: never fatal, always noted
// ---------------------------------------------------------------------------

test("untrusted fields are sanitized instead of failing the import", () => {
  const raw = JSON.stringify({
    format: PROJECT_TRANSFER_FORMAT,
    version: 1,
    project: {
      title: "   ",
      media: { path: "/tmp/v.mp4", fps: 0, width: -5, duration_ms: "x" },
      inference_mode: "quantum",
      is_nda_private: "yes",
    },
    workspace: {
      transcript: {
        locale: "",
        segments: [
          { id: "ok", start_ms: 0, end_ms: 1, text: "fine" },
          "not a segment",
          null,
        ],
      },
      tracks: [{ track_id: 3, keyframes: [] }, { track_id: "nope" }],
      shield_config: { blur_style: "lava", temporal_padding_frames: -2 },
      beeped_segment_ids: ["seg", 42, ""],
      manual_track_ids: [1, "x"],
    },
  });
  const plan = planProjectTransferImport(raw, "fresh-id");
  assert.equal(plan.ok, true);
  const proj = plan.project!;
  assert.equal(proj.title, "Imported project");
  assert.equal(proj.media.fps, 30);
  assert.equal(proj.media.width, 0);
  assert.equal(proj.media.duration_ms, 0);
  assert.equal(proj.inference_mode, "local");
  assert.equal(proj.is_nda_private, false);
  assert.equal(proj.locale, "en-US");
  const ws = plan.workspace!;
  assert.ok(ws);
  assert.equal(ws.transcript.locale, "en-US");
  // The one object segment has no UUID id and no `raw_asr`, so all three rows are malformed.
  assert.equal(ws.transcript.segments.length, 0);
  assert.ok(plan.notes.some((n) => /Dropped 3 malformed transcript segments/.test(n)));
  // Neither track row carries a usable `kind`, so both are dropped.
  assert.equal(ws.tracks.length, 0);
  assert.ok(plan.notes.some((n) => /Dropped 2 unreadable redaction tracks/.test(n)));
  assert.equal(ws.shield_config.blur_style, "gaussian");
  assert.equal(ws.shield_config.temporal_padding_frames, 0);
  assert.deepEqual(ws.beeped_segment_ids, ["seg"]);
  assert.deepEqual(ws.manual_track_ids, [1]);
});

// ---------------------------------------------------------------------------
// Schema-faithful sanitization: what survives must be something the Rust
// workspace schema (strict serde) can still read back from the store.
// ---------------------------------------------------------------------------

test("transcript segments survive only with a UUID id and whole-millisecond timings", () => {
  const good = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";
  const raw = JSON.stringify({
    format: PROJECT_TRANSFER_FORMAT,
    version: 1,
    project: makeProject("p1", "Schema"),
    workspace: {
      transcript: {
        locale: "en-US",
        asr_model_version: "whisper",
        segments: [
          // Good row: optional fields missing read as absent, one bad word row drops.
          {
            id: good,
            start_ms: 0,
            end_ms: 1_000,
            raw_asr: "hello",
            text: "Hello.",
            words: [
              { word: "hello", start_ms: 0, end_ms: 500, confidence: 0.9 },
              { word: 42, start_ms: 0, end_ms: 1 },
            ],
          },
          // Non-UUID id: Rust `Uuid` would refuse the whole workspace save.
          { id: "seg-1", start_ms: 0, end_ms: 1, raw_asr: "a", text: "a" },
          // Negative timing: Rust `u64` refuses it.
          { id: "bbbbbbbb-1111-4111-8111-bbbbbbbbbbbb", start_ms: -5, end_ms: 1, raw_asr: "b", text: "b" },
          // Fractional milliseconds: serde refuses a float for `u64`.
          { id: "cccccccc-1111-4111-8111-cccccccccccc", start_ms: 1.5, end_ms: 2, raw_asr: "c", text: "c" },
          // Missing raw_asr text: not decodable.
          { id: "dddddddd-1111-4111-8111-dddddddddddd", start_ms: 0, end_ms: 1, text: "d" },
          // Wrong-typed optional fields read as absent instead of dropping the row.
          { id: good, start_ms: 0, end_ms: 2, raw_asr: "e", text: "e", llm_draft: 7, speaker: {}, words: "nope" },
        ],
      },
    },
  });
  const plan = planProjectTransferImport(raw, "fresh-id");
  assert.equal(plan.ok, true);
  const ws = plan.workspace!;
  assert.equal(ws.transcript.segments.length, 2);
  const kept = ws.transcript.segments[0];
  assert.equal(kept.id, good);
  assert.equal(kept.llm_draft, null);
  assert.equal(kept.speaker, null);
  assert.equal(kept.words.length, 1);
  assert.deepEqual(kept.words[0], { word: "hello", start_ms: 0, end_ms: 500, confidence: 0.9 });
  assert.equal(ws.transcript.segments[1].llm_draft, null);
  assert.deepEqual(ws.transcript.segments[1].words, []);
  assert.ok(plan.notes.some((n) => /Dropped 4 malformed transcript segments/.test(n)));
});

test("redaction tracks keep only schema-intact rows and usable keyframes", () => {
  const raw = JSON.stringify({
    format: PROJECT_TRANSFER_FORMAT,
    version: 1,
    project: makeProject("p1", "Tracks"),
    workspace: {
      tracks: [
        {
          track_id: 4,
          kind: "face",
          enabled: true,
          whitelisted: "yes",
          keyframes: [
            { frame_index: 0, bbox: { x: 0.1, y: 0.2, w: 0.3, h: 0.4 }, confidence: 0.8 },
            // Fractional frame index: Rust `u64` refuses it.
            { frame_index: 1.5, bbox: { x: 0, y: 0, w: 1, h: 1 }, confidence: 0.5 },
            // Missing bbox coordinate.
            { frame_index: 2, bbox: { x: 0, y: 0, w: 1 }, confidence: 0.5 },
            { frame_index: 3, bbox: { x: 0, y: 0, w: 1, h: 1 }, confidence: "high" },
          ],
        },
        // Unknown kind: Rust enum decode would fail the whole save.
        { track_id: 5, kind: "person", keyframes: [] },
        // Negative track id.
        { track_id: -1, kind: "face", keyframes: [] },
      ],
    },
  });
  const plan = planProjectTransferImport(raw, "fresh-id");
  assert.equal(plan.ok, true);
  const ws = plan.workspace!;
  assert.equal(ws.tracks.length, 1);
  const track = ws.tracks[0];
  assert.equal(track.track_id, 4);
  assert.equal(track.kind, "face");
  assert.equal(track.enabled, true);
  // "yes" is not `true`: the flag reads as false rather than poisoning the row.
  assert.equal(track.whitelisted, false);
  assert.equal(track.keyframes.length, 1);
  assert.equal(track.keyframes[0].frame_index, 0);
  assert.ok(plan.notes.some((n) => /Dropped 2 unreadable redaction tracks/.test(n)));
  assert.ok(plan.notes.some((n) => /Dropped 3 redaction keyframes/.test(n)));
});

test("cut spans keep whole-millisecond timings and a known reason", () => {
  const raw = JSON.stringify({
    format: PROJECT_TRANSFER_FORMAT,
    version: 1,
    project: makeProject("p1", "Cuts"),
    workspace: {
      cut_spans: [
        { start_ms: 100, end_ms: 200, reason: "quantum", enabled: "yes" },
        { start_ms: -1, end_ms: 200, reason: "silence", enabled: true },
        { start_ms: 300.5, end_ms: 400, reason: "silence", enabled: true },
        "not a span",
        { start_ms: 500, end_ms: 600, reason: "repeated_take", enabled: true },
      ],
    },
  });
  const plan = planProjectTransferImport(raw, "fresh-id");
  assert.equal(plan.ok, true);
  const ws = plan.workspace!;
  assert.equal(ws.cut_spans.length, 2);
  // Unknown reason reads as `manual`; a non-boolean `enabled` reads as false.
  assert.equal(ws.cut_spans[0].reason, "manual");
  assert.equal(ws.cut_spans[0].enabled, false);
  assert.equal(ws.cut_spans[1].reason, "repeated_take");
  assert.equal(ws.cut_spans[1].enabled, true);
  assert.ok(plan.notes.some((n) => /Dropped 3 malformed cut spans/.test(n)));
});

test("numeric id lists keep only whole non-negative ids, and a foreign media id is replaced", () => {
  const newId = "99999999-1111-4111-8111-999999999999";
  const raw = JSON.stringify({
    format: PROJECT_TRANSFER_FORMAT,
    version: 1,
    project: {
      ...makeProject("p1", "Ids"),
      media: { ...makeProject("p1", "Ids").media, id: "media-1" },
    },
    workspace: { manual_track_ids: [1, -2, 3.5, "x", 7] },
  });
  const plan = planProjectTransferImport(raw, newId);
  assert.equal(plan.ok, true);
  // A media id Rust `Uuid` cannot read becomes the fresh project id instead of
  // failing the save.
  assert.equal(plan.project!.media.id, newId);
  assert.deepEqual(plan.workspace!.manual_track_ids, [1, 7]);
});

test("a malformed workspace section drops the edits but keeps the project", () => {
  const raw = JSON.stringify({
    format: PROJECT_TRANSFER_FORMAT,
    version: 1,
    project: makeProject("p1", "Half"),
    workspace: "not an object",
  });
  const plan = planProjectTransferImport(raw, "x");
  assert.equal(plan.ok, true);
  assert.equal(plan.workspace, null);
  assert.ok(plan.project);
  assert.ok(plan.notes.some((n) => /malformed workspace/.test(n)));
});

test("the file the export builder writes is the file the planner accepts", () => {
  // Guard against drift between the two halves of the transfer format.
  const proj = makeProject("33333333-3333-3333-3333-cccccccccccc", "Guard");
  const raw = buildProjectTransfer(proj, makeWorkspace(proj.id));
  const parsed = JSON.parse(raw);
  assert.equal(parsed.format, PROJECT_TRANSFER_FORMAT);
  assert.equal(parsed.version, PROJECT_TRANSFER_VERSION);
  assert.equal(typeof parsed.exported_at, "string");
  assert.ok(raw.endsWith("\n"));
});