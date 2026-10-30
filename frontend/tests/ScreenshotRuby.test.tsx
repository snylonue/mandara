import { afterEach, expect, it, vi } from "vitest";
import { screenshotRuby } from "../src/screenshotRuby";

const originalRects = Object.getOwnPropertyDescriptor(Range.prototype, "getClientRects");
afterEach(() => {
  vi.restoreAllMocks();
  if (originalRects) Object.defineProperty(Range.prototype, "getClientRects", originalRects);
  else Reflect.deleteProperty(Range.prototype, "getClientRects");
  document.body.replaceChildren();
});

function setup({ vertical = false, scale = 1, padding = 0, mismatch = false, reflow = false } = {}) {
  const controller = new AbortController();
  const ruby = screenshotRuby(controller.signal);
  const source = document.createElement("p");
  source.innerHTML = '正文<ruby>漢字<rt>かんじ</rt></ruby>第二行';
  source.style.cssText = "height:60px;width:240px";
  document.body.append(source);
  const clone = source.cloneNode(true) as HTMLElement;
  const box = new DOMRect(0, 0, (240 + (vertical ? padding : 0)) * scale, (60 + (vertical ? 0 : padding)) * scale);
  vi.spyOn(Element.prototype, "getBoundingClientRect").mockReturnValue(box);
  const computed = window.getComputedStyle.bind(window);
  vi.spyOn(window, "getComputedStyle").mockImplementation(node => {
    const style = computed(node);
    return new Proxy(style, { get(target, key) {
      if (key === "display") return node.tagName === "P" ? "block" : "inline";
      if (key === "transform" || key === "rotate") return "none";
      if (key === "writingMode") return vertical ? "vertical-rl" : "horizontal-tb";
      if (key === "getPropertyValue") return (property: string) => property === (vertical ? "padding-left" : "padding-top") ? padding + "px" : target.getPropertyValue(property);
      return Reflect.get(target, key);
    } });
  });
  const native = [new DOMRect(2, 4, 30, 25), new DOMRect(32, 4, 34, 25), new DOMRect(32, -3, 34, 12), new DOMRect(2, 34, 64, 25)];
  Object.defineProperty(Range.prototype, "getClientRects", { configurable: true, value: function (this: Range) {
    const node = this.commonAncestorContainer as HTMLElement;
    const original = node === source;
    const moved = node.localName === "reader-screenshot-inline";
    const shift = original ? 0 : 3 * scale + (moved ? parseFloat(vertical ? node.style.left : node.style.top) * scale : 0);
    return native.map((r, i) => new DOMRect(
      r.x + (vertical ? shift : 0), r.y + (vertical ? 0 : shift),
      r.width + (!original && mismatch && i === 1 ? 1 : 0) + (moved && reflow ? 2 : 0), r.height,
    ));
  } });
  ruby.track(clone, new Map([[clone, source]]));
  const svg = '<svg xmlns="http://www.w3.org/2000/svg"><foreignObject width="400" height="400">' + new XMLSerializer().serializeToString(clone) + '</foreignObject></svg>';
  return { ruby, svg, source, controller };
}

it.each([{ vertical: false }, { vertical: true }, { scale: 2 }, { padding: 8 }])("preserves the complete inline ruby layer with measured geometry: %j", async options => {
  const { ruby, svg, source } = setup(options);
  const before = source.outerHTML;
  const result = new DOMParser().parseFromString(await ruby.restore(svg), "image/svg+xml");
  const block = result.querySelector("p")!;
  const inline = block.firstElementChild as HTMLElement;
  expect(inline.localName).toBe("reader-screenshot-inline");
  expect(inline.style.getPropertyValue(options.vertical ? "left" : "top")).toBe("-3px");
  expect(inline.querySelector("ruby")!.textContent).toBe("漢字かんじ");
  expect(block.style.height).toBe("60px");
  expect(block.textContent).toBe(source.textContent);
  expect(source.outerHTML).toBe(before);
  expect(new XMLSerializer().serializeToString(result)).not.toContain("data-reader-ruby-");
  expect(document.body.children).toHaveLength(1);
});

it.each([{ mismatch: true }, { reflow: true }])("does not disguise reflow or a failed inline correction: %j", async options => {
  const { ruby, svg, source } = setup(options);
  const result = await ruby.restore(svg);
  expect(result).not.toContain("reader-screenshot-inline");
  expect(new DOMParser().parseFromString(result, "image/svg+xml").querySelector("p")!.textContent).toBe(source.textContent);
  expect(document.body.children).toHaveLength(1);
});

it("does not mount a probe for documents without ruby", async () => {
  const ruby = screenshotRuby(new AbortController().signal);
  const root = document.createElement("p");
  root.textContent = "普通段落";
  ruby.track(root, new Map([[root.cloneNode(true) as HTMLElement, root]]));
  const append = vi.spyOn(document.body, "append");
  expect(await ruby.restore("<svg/>")).toBe("<svg/>");
  expect(append).not.toHaveBeenCalled();
});

it("removes the hidden probe if font readiness is cancelled", async () => {
  const { ruby, svg, controller } = setup();
  const fonts = Object.getOwnPropertyDescriptor(document, "fonts");
  Object.defineProperty(document, "fonts", { configurable: true, value: { ready: new Promise(() => {}) } });
  try {
    const restoring = ruby.restore(svg);
    expect(document.body.children).toHaveLength(2);
    const reason = new Error("cancelled");
    controller.abort(reason);
    await expect(restoring).rejects.toBe(reason);
    expect(document.body.children).toHaveLength(1);
  } finally {
    if (fonts) Object.defineProperty(document, "fonts", fonts);
    else Reflect.deleteProperty(document, "fonts");
  }
});
