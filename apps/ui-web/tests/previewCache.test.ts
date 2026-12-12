import assert from "node:assert/strict";
import test from "node:test";
import {
  describePreviewCacheUsage,
  formatCacheBytes,
  resolvePreviewCacheClearNotice,
} from "../src/domainExt.ts";

test("formatCacheBytes uses binary units with one decimal below 10", () => {
  assert.equal(formatCacheBytes(0), "0 B");
  assert.equal(formatCacheBytes(-5), "0 B");
  assert.equal(formatCacheBytes(Number.NaN), "0 B");
  assert.equal(formatCacheBytes(512), "512 B");
  assert.equal(formatCacheBytes(1024), "1.0 KB");
  assert.equal(formatCacheBytes(1536), "1.5 KB");
  assert.equal(formatCacheBytes(15 * 1024), "15 KB");
  assert.equal(formatCacheBytes(4.2 * 1024 * 1024), "4.2 MB");
  assert.equal(formatCacheBytes(4 * 1024 * 1024 * 1024), "4.0 GB");
});

test("describePreviewCacheUsage reports proxies first and temps second", () => {
  assert.equal(
    describePreviewCacheUsage({
      proxy_files: 0,
      proxy_bytes: 0,
      temp_files: 0,
      temp_bytes: 0,
    }),
    "Preview cache is empty"
  );
  assert.equal(
    describePreviewCacheUsage({
      proxy_files: 1,
      proxy_bytes: 2048,
      temp_files: 0,
      temp_bytes: 0,
    }),
    "1 proxy · 2.0 KB"
  );
  assert.equal(
    describePreviewCacheUsage({
      proxy_files: 3,
      proxy_bytes: 128 * 1024 * 1024,
      temp_files: 2,
      temp_bytes: 4096,
    }),
    "3 proxies · 128 MB · 2 temp files · 4.0 KB"
  );
  // Garbage in degrades to the empty-cache line, never to "NaN".
  assert.equal(
    describePreviewCacheUsage({
      proxy_files: Number.NaN,
      proxy_bytes: -1,
      temp_files: 0,
      temp_bytes: 0,
    }),
    "Preview cache is empty"
  );
});

test("resolvePreviewCacheClearNotice never calls an empty cache a failure", () => {
  const empty = resolvePreviewCacheClearNotice({
    freed_bytes: 0,
    removed_proxies: 0,
    removed_temp_files: 0,
  });
  assert.equal(empty.tone, "info");
  assert.match(empty.message, /already empty/i);

  const proxies = resolvePreviewCacheClearNotice({
    freed_bytes: 3 * 1024 * 1024,
    removed_proxies: 2,
    removed_temp_files: 0,
  });
  assert.equal(proxies.tone, "success");
  assert.match(proxies.message, /Freed 3.0 MB/);
  assert.match(proxies.message, /2 proxies removed/);
  assert.doesNotMatch(proxies.message, /temp/);

  const mixed = resolvePreviewCacheClearNotice({
    freed_bytes: 1024,
    removed_proxies: 1,
    removed_temp_files: 1,
  });
  assert.equal(mixed.tone, "success");
  assert.match(mixed.message, /1 proxy and 1 temp file removed/);
});