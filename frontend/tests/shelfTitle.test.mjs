import { strict as assert } from "node:assert";
import { test } from "node:test";
import { shelfBookTitle } from "../src/shelfTitle.ts";

const entry = (title, seriesTitle = null) => ({
  book: { title },
  series: seriesTitle === null ? null : { title: seriesTitle },
});

// A subtitle or alternate-language title conveys more than a volume number and must stand on its own.
test("does not change meaningful volume titles or aliases", () => {
  assert.equal(shelfBookTitle(entry("第一卷 明神凛音绝不出错", "你的解谜由我证明(你的解谜由我作答)")),
    "第一卷 明神凛音绝不出错");
  assert.equal(shelfBookTitle(entry("運命の人は、嫁の妹でした。", "命定之人是妻子的妹妹。")),
    "運命の人は、嫁の妹でした。");
});

// Chinese, full-width and spaced numbers need the series for context but keep their original spelling.
test("prefixes ordinal-only titles with the series name", () => {
  for (const title of ["第一卷", "第1卷", "第２卷", "第十二卷", "第 3 卷"]) {
    assert.equal(shelfBookTitle(entry(title, "系列书名")), "系列书名 · " + title);
  }
});

// An existing series prefix or exact title match must not produce a second copy of the series name.
test("does not duplicate an already qualified title", () => {
  assert.equal(shelfBookTitle(entry("示例小说 第1卷", "示例小说")), "示例小说 第1卷");
  assert.equal(shelfBookTitle(entry("示例小说", "示例小说")), "示例小说");
});

// Without series metadata, even a bare ordinal must be displayed verbatim.
test("does not guess a series name for standalone titles", () => {
  for (const title of ["第一卷", "异世界系 異セカイ系link world", "你的解谜由我证明(你的解谜由我作答)"]) {
    assert.equal(shelfBookTitle(entry(title)), title);
  }
});
