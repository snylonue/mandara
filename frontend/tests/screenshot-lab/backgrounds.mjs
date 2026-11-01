import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import { dirname, resolve, join } from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "../../node_modules/vite/dist/node/index.js";
import { PNG } from "pngjs";

const dir = dirname(fileURLToPath(import.meta.url));
const output = resolve(process.env.LAB_OUTPUT || join(dir, "results/backgrounds"));
const tile = new PNG({ width: 1, height: 1 }); tile.data.set([214, 232, 248, 255]);
const tileBytes = PNG.sync.write(tile);
const server = await createServer({
  root: resolve(dir, "../.."),
  server: { host: "127.0.0.1", port: 0, hmr: false, proxy: { "/api": null } },
  plugins: [{ name: "background-test-image", configureServer(server) {
    server.middlewares.use("/api/images/background-tile", (_req, res) => {
      res.setHeader("Content-Type", "image/png"); res.end(tileBytes);
    });
  } }],
  logLevel: "error",
});
const cases = [
  { id: "white", css: "#capture{background:#fff}" },
  { id: "dark", css: "#capture{background:#223344;color:#eee}" },
  { id: "image", css: '#capture{position:relative}#backdrop{position:absolute;inset:0;background:url("/api/images/background-tile")}p{position:relative}' },
  { id: "gradient", css: "#capture{background:linear-gradient(90deg,#cce5ff,#ffe0b0)}" },
  { id: "translucent", css: "html{background:transparent!important}#capture{background:#224466;opacity:.5}", alpha: 128 },
  { id: "current-color", css: "#capture{color:#385577;background:currentColor}p{color:#eee;border-left:4px solid currentColor}" },
];
const pixel = (png, x, y) => Array.from(png.data.subarray((y * png.width + x) * 4, (y * png.width + x + 1) * 4));
let browser;
try {
  await mkdir(output, { recursive: true });
  await server.listen();
  browser = await chromium.launch({ executablePath: process.env.CHROMIUM_EXECUTABLE });
  for (const width of [772, 390]) for (const fixture of cases) {
    const page = await browser.newPage({ viewport: { width: 900, height: 800 }, deviceScaleFactor: 2 });
    try {
      await page.goto("http://127.0.0.1:" + server.httpServer.address().port + "/tests/screenshot-lab/index.html");
      await page.waitForFunction(() => window.lab);
      const result = await page.evaluate(async ({ fixture, width }) => {
        const { fixtures } = await import("/tests/screenshot-lab/fixtures.mjs");
        const id = "background-" + fixture.id;
        fixtures.push({ id, css: "#capture{padding:0}p{font-size:18px;line-height:2;margin:0 0 18px;text-indent:2em}#prefix{color:#b00;text-shadow:1px 1px red;text-decoration:underline}#prefix::before{content:'前文：';-webkit-text-fill-color:red!important}" + fixture.css,
          body: '<div id="backdrop"></div><p id="first"><span id="prefix">不能输出的开头</span><span id="start">这是用于截图检查的选中正文，保留原来的字体与换行。</span></p><p>段落之间的背景应当连续，不能变成透明的条纹。</p><p id="last"><span id="end">选中最后一段。</span><span id="suffix">不能输出的结尾</span></p>' });
        await window.lab.setup(id, width, 700);
        const doc = document.querySelector("iframe").contentDocument;
        const range = doc.createRange();
        range.setStart(doc.querySelector("#start").firstChild, 0);
        range.setEnd(doc.querySelector("#end").firstChild, 6);
        const selection = doc.getSelection(); selection.removeAllRanges(); selection.addRange(range);
        const { selectedEpubContent, renderReaderScreenshot } = await import("/src/readerScreenshot.ts");
        const { renderEpubScreenshot } = await import("/src/epubScreenshot.ts");
        const excerpt = selectedEpubContent(doc, selection); selection.removeAllRanges();
        const bounds = range.getBoundingClientRect();
        const clip = { x: Math.floor(bounds.left), y: Math.floor(bounds.top), width: Math.ceil(bounds.right) - Math.floor(bounds.left), height: Math.ceil(bounds.bottom) - Math.floor(bounds.top) };
        const first = doc.querySelector("#first").getBoundingClientRect(), second = doc.querySelectorAll("p")[1].getBoundingClientRect();
        const gap = { x: 8, y: Math.floor((first.bottom + second.top) / 2) - clip.y };
        const excluded = ["#prefix", "#suffix"].map(selector => {
          const r = doc.querySelector(selector).getBoundingClientRect();
          return { x: r.left - clip.x, y: r.top - clip.y, width: r.width, height: r.height };
        });
        const passage = await renderEpubScreenshot(excerpt.document, excerpt.viewport.width, 12000, excerpt.viewport.height, undefined, excerpt.capture);
        const png = await renderReaderScreenshot({ ...excerpt, style: { background: "#f4ecd8", foreground: "#222", muted: "#888", accent: "#287", fontFamily: "serif" } });
        const data = await new Promise(resolve => { const reader = new FileReader(); reader.onload = () => resolve(reader.result); reader.readAsDataURL(png); });
        const mask = Array.from(range.getClientRects(), r => ({ x: r.left - clip.x, y: r.top - clip.y, width: r.width, height: r.height }));
        return { clip, gap, excluded, mask, passage: passage.toDataURL(), final: data };
      }, { fixture, width });
      const frame = await page.locator("iframe").boundingBox();
      const native = PNG.sync.read(await page.screenshot({ clip: { ...result.clip, x: result.clip.x + frame.x, y: result.clip.y + frame.y } }));
      const passage = PNG.sync.read(Buffer.from(result.passage.split(",")[1], "base64"));
      const final = PNG.sync.read(Buffer.from(result.final.split(",")[1], "base64"));
      const x = result.gap.x * 2, y = result.gap.y * 2;
      const sample = pixel(passage, x, y);
      if (fixture.alpha) {
        assert.equal(sample[3], fixture.alpha, "Ancestor opacity must not be composited twice");
        assert.deepEqual(sample, [34, 68, 102, 128]);
      } else {
        const expected = pixel(native, x, y);
        // Native compositor and SVG gradient sampling may differ by one RGB step.
        assert(sample.every((value, channel) => Math.abs(value - expected[channel]) <= (fixture.id === "gradient" && channel < 3 ? 1 : 0)), "Paragraph gaps must retain native book backgrounds: " + sample + " vs " + expected);
        assert.deepEqual(pixel(final, x + 32, y + 32), sample, "Reader color must not replace book backgrounds");
      }
      // The solid-background cases also prove unselected text and its shadows,
      // decorations and generated content do not leak into the rectangular crop.
      if (["white", "dark"].includes(fixture.id)) for (const rect of result.excluded) {
        for (let yy = Math.ceil(rect.y * 2) + 2; yy < Math.min(passage.height, (rect.y + rect.height) * 2 - 2); yy++) {
          for (let xx = Math.max(0, Math.ceil(rect.x * 2)); xx < Math.min(passage.width, (rect.x + rect.width) * 2); xx++) {
            assert.deepEqual(pixel(passage, xx, yy), sample, "Unselected text must stay hidden");
          }
        }
      }
      if (["white", "dark"].includes(fixture.id)) {
        let ink = 0, matched = 0;
        for (let yy = 0; yy < passage.height; yy++) for (let xx = 0; xx < passage.width; xx++) {
          if (!result.mask.some(r => xx / 2 > r.x + 1 && xx / 2 < r.x + r.width - 1 && yy / 2 > r.y + 1 && yy / 2 < r.y + r.height - 1)) continue;
          const expected = pixel(native, xx, yy), actual = pixel(passage, xx, yy);
          if (!expected.some((value, channel) => channel < 3 && Math.abs(value - sample[channel]) > 20)) continue;
          ink++;
          if (expected.every((value, channel) => Math.abs(value - actual[channel]) <= 3)) matched++;
        }
        assert(ink > 100 && matched / ink > 0.99, "Selected text must retain native glyph paint and position");
      }
      const name = fixture.id + "-" + width;
      await writeFile(join(output, name + ".png"), Buffer.from(result.final.split(",")[1], "base64"));
      console.log("PASS " + name);
    } finally { await page.close(); }
  }
} finally {
  await browser?.close();
  await server.close();
}
