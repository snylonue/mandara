import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { screenshotDocument } from "../src/screenshotDocument";
import { screenshotLayout } from "../src/screenshotLayout";
import { screenshotStyles } from "../src/screenshotStyles";

// CSS matching and layout are exercised in real browsers by screenshot-lab.
// These tests isolate serialization, resources, scope and cleanup from jsdom.
vi.mock("../src/screenshotLayout", () => ({ screenshotLayout: vi.fn() }));
vi.mock("../src/screenshotStyles", () => ({ screenshotStyles: vi.fn() }));
const project = vi.fn();
beforeEach(() => { project.mockResolvedValue(undefined); vi.mocked(screenshotLayout).mockReturnValue(project); });
afterEach(() => { document.body.replaceChildren(); vi.clearAllMocks(); });
const options = () => ({ signal: new AbortController().signal, clip: { x: 12, y: 16, width: 240, height: 90 },
  resource: (url: string) => url === "/api/images/pic" ? "data:image/png;base64,AAAA" : url,
  css: (value: string) => value, fontEmbedCSS: '@font-face{font-family:"测试字体";src:url(data:font/woff2;base64,AAAA)}' });
const parse = (url: string) => new DOMParser().parseFromString(decodeURIComponent(url.slice(url.indexOf(",") + 1)), "image/svg+xml");

// Retain the real selector tree and text nodes so generated content still comes from CSS.
it("keeps complete DOM, styles and text-node correspondence instead of synthetic pseudo elements", async () => {
  const scope = document.createElement("article");
  scope.innerHTML = '<style>p::before{content:counter(chapter)}p{line-height:1.8}</style><p>正文<strong>强调</strong></p>';
  document.body.append(scope); const before = scope.outerHTML;
  const result = parse((await screenshotDocument(scope, options())).url);
  expect(result.querySelector("parsererror")).toBeNull();
  expect(result.querySelector("p")!.textContent).toBe("正文强调");
  expect(result.querySelector("article style")!.textContent).toContain("content:counter(chapter)");
  expect(result.querySelector("foreignObject")!.getAttribute("width")).toBe(String(window.innerWidth));
  expect(result.documentElement.getAttribute("viewBox")).toBe("12 16 240 90");
  expect(result.querySelector("script")).toBeNull();
  const pairs = vi.mocked(screenshotLayout).mock.lastCall![1];
  expect(pairs.has(scope.querySelector("p")!.firstChild!)).toBe(true);
  expect(vi.mocked(screenshotStyles).mock.lastCall![1].has(document.documentElement)).toBe(true);
  expect(project).toHaveBeenCalledOnce(); expect(scope.outerHTML).toBe(before);
});

// The background pass suppresses foreground paint without changing metrics or color-dependent styles.
it("serializes a separate background pass without changing text geometry or currentColor", async () => {
  const scope = document.createElement("article");
  scope.innerHTML = '<p style="color:navy;background:currentColor;border:1px solid currentColor;-webkit-text-fill-color:red!important">未选中<strong>强调</strong><ruby>汉字<rt>かんじ</rt></ruby></p><img src="/api/images/pic"><svg xmlns="http://www.w3.org/2000/svg"><text>插图文字</text></svg>';
  document.body.append(scope); const before = scope.outerHTML;
  const result = await screenshotDocument(scope, { ...options(), background: true });
  const foreground = parse(result.url), background = parse(result.backgroundUrl!);
  expect(background.querySelector("parsererror")).toBeNull();
  const p = background.querySelector("p") as HTMLElement;
  expect(p.textContent).toBe(foreground.querySelector("p")!.textContent);
  expect(p.style.color).toBe("navy"); expect(p.style.background).toBe("currentcolor");
  expect(p.style.getPropertyValue("-webkit-text-fill-color")).toBe("transparent");
  expect(p.style.getPropertyPriority("-webkit-text-fill-color")).toBe("important");
  expect(p.style.getPropertyValue("text-shadow")).toBe("none");
  expect(p.style.getPropertyValue("text-decoration-color")).toBe("transparent");
  expect((foreground.querySelector("p") as HTMLElement).style.getPropertyValue("-webkit-text-fill-color")).toBe("red");
  for (const node of background.querySelector("foreignObject")!.querySelectorAll("img,svg,svg *")) expect((node as HTMLElement).style.visibility).toBe("hidden");
  expect(background.querySelector("head style")!.textContent).toContain("*::first-letter");
  expect(project).toHaveBeenCalledOnce(); expect(scope.outerHTML).toBe(before);
});

// Serialize the chosen responsive image and language context without rewriting the live document.
it("embeds selected image candidates, namespaces and language without changing source attributes", async () => {
  const scope = document.createElement("article");
  scope.innerHTML = '<p lang="ja" epub:type="footnote">日本語</p><img src="/api/images/unused" srcset="/api/images/pic 2x"><svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"><image href="/api/images/pic" xlink:href="/api/images/pic"/></svg>';
  document.body.append(scope); const before = scope.outerHTML;
  Object.defineProperty(scope.querySelector("img"), "currentSrc", { value: "/api/images/pic" });
  const result = parse((await screenshotDocument(scope, options())).url);
  expect(result.querySelector("parsererror")).toBeNull();
  expect(result.querySelector("img")!.getAttribute("src")).toBe("data:image/png;base64,AAAA");
  expect(result.querySelector("img")!.hasAttribute("srcset")).toBe(false);
  expect(result.querySelector("image")!.getAttributeNS("http://www.w3.org/1999/xlink", "href")).toBe("data:image/png;base64,AAAA");
  expect(result.querySelector("p")!.getAttributeNS("http://www.w3.org/XML/1998/namespace", "lang")).toBe("ja");
  expect(scope.outerHTML).toBe(before);
});

// Surrounding elements still occupy space but must not paint over the visible capture region.
it("hides outside paint while retaining its layout and restoring visible inherited content", async () => {
  const scope = document.createElement("article"), sibling = document.createElement("aside");
  scope.textContent = "选中正文"; sibling.textContent = "界面";
  document.body.append(sibling, scope);
  const result = parse((await screenshotDocument(scope, options())).url);
  expect((result.querySelector("aside") as HTMLElement).style.visibility).toBe("hidden");
  expect((result.querySelector("article") as HTMLElement).style.visibility).toBe("visible");
  expect(result.querySelector("aside")!.textContent).toBe("界面");
});

// Compare client and border-box widths so overlay and reserved scrollbars keep distinct layouts.
it("does not invent overlay scrollbar space or remove native reserved space", async () => {
  const scope = document.createElement("article");
  const overlay = document.createElement("div"), reserved = document.createElement("div");
  for (const source of [overlay, reserved]) {
    source.style.cssText = "overflow-y:auto;border:2px solid red";
    Object.defineProperties(source, { offsetWidth: { value: 200 }, clientWidth: { value: source === overlay ? 196 : 180 } });
    scope.append(source);
  }
  document.body.append(scope);
  const result = parse((await screenshotDocument(scope, options())).url);
  const [a, b] = result.querySelectorAll("article div");
  expect((a as HTMLElement).style.getPropertyValue("scrollbar-width")).toBe("none");
  expect((b as HTMLElement).style.getPropertyValue("scrollbar-width")).toBe("");
});

// A layout verification error must propagate without returning an image or modifying the original text.
it("rejects a failed geometry contract without returning an unverified image", async () => {
  const scope = document.createElement("article"); scope.textContent = "正文"; document.body.append(scope);
  project.mockRejectedValueOnce(new Error("capture-layout-mismatch"));
  await expect(screenshotDocument(scope, options())).rejects.toThrow("capture-layout-mismatch");
  expect(scope.textContent).toBe("正文");
});

// The outer SVG and inner document must agree on the source's initial writing direction and axes.
it("carries the native initial writing axes into the SVG viewport and formatting context", async () => {
  const previous = document.documentElement.getAttribute("style");
  document.documentElement.style.writingMode = "vertical-rl"; document.documentElement.style.direction = "rtl";
  try {
    const scope = document.createElement("article"); scope.textContent = "纵排正文"; document.body.append(scope);
    const result = parse((await screenshotDocument(scope, options())).url);
    for (const element of [result.documentElement, result.querySelector("foreignObject")!]) {
      expect((element as unknown as SVGElement).style.writingMode).toBe("vertical-rl");
      expect((element as unknown as SVGElement).style.direction).toBe("rtl");
    }
  } finally {
    if (previous === null) document.documentElement.removeAttribute("style"); else document.documentElement.setAttribute("style", previous);
  }
});
