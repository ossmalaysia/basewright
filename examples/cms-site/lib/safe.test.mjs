// node --test examples/cms-site/lib/safe.test.mjs (Node 22.18 or later reads the .ts file as it is)
import test from "node:test";
import assert from "node:assert/strict";
import { jsonLd, sitePath } from "./safe.ts";

test("structured data cannot end its script tag and reads back the same", () => {
  const data = { headline: "a </script> <!-- b", n: 1, none: undefined };
  const out = jsonLd(data);
  assert.ok(!out.includes("<"));
  assert.deepEqual(JSON.parse(out), { headline: data.headline, n: 1 });
});

test("a path on this site is kept as it is", () => {
  for (const p of ["/", "/blog/my-draft", "/blog?x=1#top", "/hub/a%20b", "/search?q=https://example.com"]) assert.equal(sitePath(p), p);
});

test("an address that leaves the site is refused", () => {
  for (const p of ["", "blog", "https://other.test/", "//other.test", "/\\other.test", "/\t/other.test", "/\n/other.test", "/.//other.test", "//"]) assert.equal(sitePath(p), null, JSON.stringify(p));
});
