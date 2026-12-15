import { expect, it } from "vitest";
import { screenshotSelectors } from "../src/screenshotStyles";

// Split only at top-level commas, not inside quoted attributes, escapes or nested selector functions.
it.each([
  ["p, span", ["p", "span"]],
  ['[data-value="a,b"],p', ['[data-value="a,b"]', "p"]],
  [":is(h1,h2),:not(.a,.b)", [":is(h1,h2)", ":not(.a,.b)"]],
  [":nth-child(2n of :is(p,span)),a", [":nth-child(2n of :is(p,span))", "a"]],
  [".a\\,b,p", [".a\\,b", "p"]],
  ["& > p, &::before", ["& > p", "&::before"]],
  ['[data-value="a\\",b"],a', ['[data-value="a\\",b"]', "a"]],
  ["svg|text::first-letter, p:before", ["svg|text::first-letter", "p:before"]],
])("keeps native selector branches intact: %s", (source, expected) => {
  expect(screenshotSelectors(source as string)).toEqual(expected);
});
