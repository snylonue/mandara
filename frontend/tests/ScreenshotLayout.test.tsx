import { afterEach, expect, it, vi } from "vitest";
import { screenshotLayout } from "../src/screenshotLayout";

const rangeRects = Object.getOwnPropertyDescriptor(Range.prototype, "getClientRects");
const matrix = Object.getOwnPropertyDescriptor(SVGSVGElement.prototype, "getScreenCTM");
const fonts = Object.getOwnPropertyDescriptor(document, "fonts");
afterEach(() => {
  vi.restoreAllMocks(); document.body.replaceChildren();
  for (const [object, key, original] of [[Range.prototype, "getClientRects", rangeRects], [SVGSVGElement.prototype, "getScreenCTM", matrix], [document, "fonts", fonts]] as const) {
    if (original) Object.defineProperty(object, key, original); else Reflect.deleteProperty(object, key);
  }
});

function setup({ scale = 1, dx = 0, dy = 3, mismatch = false, display = "block", positioned = false } = {}) {
  const source = document.createElement("section");
  source.style.cssText = "display:" + display + ";width:240px;height:60px";
  source.innerHTML = '<span style="display:inline;width:30px;height:25px">强调</span>普通正文换行';
  if (positioned) (source.firstElementChild as HTMLElement).style.cssText += ";position:relative;left:0;right:3px;top:0;bottom:3px";
  document.body.append(source);
  const clone = source.cloneNode(true) as HTMLElement;
  const pairs = new Map<Node, Node>();
  const pair = (a: Node, b: Node) => { pairs.set(a, b); for (let i = 0; i < a.childNodes.length; i++) pair(a.childNodes[i], b.childNodes[i]); };
  pair(source, clone);
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  const object = document.createElementNS(svg.namespaceURI, "foreignObject"); object.append(clone); svg.append(object);
  const span = source.firstElementChild!, copiedSpan = clone.firstElementChild!;
  const computed = window.getComputedStyle.bind(window);
  vi.spyOn(window, "getComputedStyle").mockImplementation((element, pseudo) => pseudo ? ({ content: "none", position: "static", cssFloat: "none", display: "inline", zoom: "1", left: "auto", right: "auto", top: "auto", bottom: "auto", getPropertyValue: () => "" } as unknown as CSSStyleDeclaration) : computed(element));
  const relative = (element: Element | null) => {
    let x = 0, y = 0;
    for (; element && element !== clone; element = element.parentElement) { x += parseFloat((element as HTMLElement).style.left) || 0; y += parseFloat((element as HTMLElement).style.top) || 0; }
    return { x, y };
  };
  vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(function (this: Element) {
    if (this === source || this === clone || this === svg) return new DOMRect(0, 0, 240 * scale, 60 * scale);
    if (this === span || this === copiedSpan) {
      const shift = relative(this);
      return new DOMRect((10 + (this === copiedSpan ? dx : 0) + shift.x) * scale, (4 + (this === copiedSpan ? dy : 0) + shift.y) * scale, 30 * scale, 25 * scale);
    }
    return new DOMRect();
  });
  Object.defineProperty(SVGSVGElement.prototype, "getScreenCTM", { configurable: true, value: () => null });
  Object.defineProperty(Range.prototype, "getClientRects", { configurable: true, value: function (this: Range) {
    const node = this.startContainer;
    const original = source.contains(node), parent = node.parentElement!;
    const first = original ? parent === span : parent === copiedSpan;
    const rects = first ? [new DOMRect(10, 4, 30, 25)] : [new DOMRect(40, 4, 60, 25), new DOMRect(10, 34, 90, 25)];
    const shift = original ? { x: 0, y: 0 } : relative(parent);
    return rects.map((rect, i) => new DOMRect((rect.x + (original ? 0 : dx) + shift.x) * scale, (rect.y + (original ? 0 : dy) + shift.y) * scale, (rect.width + (!original && mismatch && i === 0 ? 1 : 0)) * scale, rect.height * scale));
  } });
  const controller = new AbortController();
  return { source, clone, svg: svg as SVGSVGElement, pairs, controller,
    restore: screenshotLayout(source, pairs, { x: 0, y: 0, width: 240 * scale, height: 60 * scale }, controller.signal) };
}

// Correct consistent offsets in the export clone while preserving source text, structure and inline order.
it.each([{}, { scale: 2 }, { dx: 3, dy: 0 }, { display: "table-cell" }, { positioned: true }])("validates and aligns ordinary inline flow without any annotation markup: %j", async options => {
  const { source, clone, svg, restore } = setup(options); const before = source.outerHTML;
  const span = clone.firstElementChild!;
  await restore(svg);
  expect(source.outerHTML).toBe(before);
  expect(clone.firstElementChild).toBe(span);
  expect(span.parentElement).toBe(clone);
  expect(clone.querySelector("reader-capture-text")).not.toBeNull();
  expect(clone.textContent).toBe(source.textContent);
  expect(document.documentElement.children).toHaveLength(2);
});

// A matching clone should pass verification without any corrective DOM changes.
it("does not rewrite flow that already satisfies the source contract", async () => {
  const { clone, svg, restore } = setup({ dy: 0 }); const before = clone.outerHTML;
  await restore(svg); expect(clone.outerHTML).toBe(before);
});

// Different line-by-line shifts indicate reflow, not a single translation the renderer can undo.
it("rejects nonuniform reflow instead of silently treating it as an offset", async () => {
  const { source, svg, restore } = setup({ mismatch: true }); const before = source.outerHTML;
  await expect(restore(svg)).rejects.toThrow("capture-layout-reflow");
  expect(source.outerHTML).toBe(before); expect(document.documentElement.children).toHaveLength(2);
});

// Cancelling while fonts are pending must remove the measurement host and preserve the abort reason.
it("cancels font readiness and always releases the closed-shadow probe", async () => {
  const { svg, restore, controller } = setup();
  Object.defineProperty(document, "fonts", { configurable: true, value: { ready: new Promise(() => {}) } });
  const pending = restore(svg); expect(document.documentElement.children).toHaveLength(3);
  const reason = new Error("cancelled"); controller.abort(reason);
  await expect(pending).rejects.toBe(reason); expect(document.documentElement.children).toHaveLength(2);
});

// Matching rectangles are insufficient if the clone would paint the text in a different color.
it("rejects changed paint even when all geometry still agrees", async () => {
  const { clone, svg, restore } = setup({ dy: 0 });
  const original = vi.mocked(window.getComputedStyle).getMockImplementation()!;
  vi.mocked(window.getComputedStyle).mockImplementation((element, pseudo) => {
    const style = original(element, pseudo);
    if (element !== clone || pseudo) return style;
    return new Proxy(style, { get(target, key) {
      if (key === "getPropertyValue") return (property: string) => property === "color" ? "rgb(255, 0, 0)" : target.getPropertyValue(property);
      const value = Reflect.get(target, key); return typeof value === "function" ? value.bind(target) : value;
    } });
  });
  await expect(restore(svg)).rejects.toThrow("capture-paint-mismatch");
  expect(document.documentElement.children).toHaveLength(2);
});
