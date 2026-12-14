import assert from "node:assert/strict";
import test from "node:test";
import {
  describeBackendConnection,
  type BackendConnectionLike,
} from "../src/domainExt.ts";

function report(
  overrides: Partial<BackendConnectionLike> = {}
): BackendConnectionLike {
  return {
    protocol_version: "v1",
    expected_protocol_version: "v1",
    compatible: true,
    latency_ms: 42,
    ...overrides,
  };
}

test("a compatible backend reads as a success naming the protocol tag and latency", () => {
  const notice = describeBackendConnection(report());
  assert.equal(notice.tone, "success");
  assert.match(notice.message, /Backend reachable/);
  assert.match(notice.message, /protocol v1/);
  assert.match(notice.message, /probe 42 ms/);
});

test("a foreign protocol tag is a warning that says what it means, not a failure", () => {
  const notice = describeBackendConnection(
    report({ protocol_version: "v2", compatible: false })
  );
  assert.equal(notice.tone, "warning");
  assert.match(notice.message, /reachable but speaks protocol v2/);
  assert.match(notice.message, /this build implements v1/);
  assert.match(notice.message, /refused/);
});

test("an empty protocol answer stays readable instead of rendering a blank tag", () => {
  const notice = describeBackendConnection(
    report({ protocol_version: "  ", compatible: false })
  );
  assert.equal(notice.tone, "warning");
  assert.match(notice.message, /speaks protocol \(empty\)/);
});

test("a zero-millisecond probe renders honestly", () => {
  const notice = describeBackendConnection(report({ latency_ms: 0 }));
  assert.equal(notice.tone, "success");
  assert.match(notice.message, /probe 0 ms/);
});