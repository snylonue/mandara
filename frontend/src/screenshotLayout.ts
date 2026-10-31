import { waitForScreenshot } from "./screenshotTask";

export interface ScreenshotBox { x: number; y: number; width: number; height: number }
const paintProperties = ["color", "background-color", "font-family", "font-size", "font-style", "font-weight", "font-stretch", "font-kerning", "font-variant", "font-feature-settings", "font-variation-settings", "line-height", "letter-spacing", "word-spacing", "text-transform", "text-shadow", "text-decoration-line", "text-decoration-color", "text-decoration-style", "opacity", "-webkit-text-fill-color", "-webkit-text-stroke-color", "-webkit-text-stroke-width"];
const paintValues = (style: CSSStyleDeclaration) => paintProperties.map(property => style.getPropertyValue(property));
const close = (a: number, b: number) => Math.abs(a - b) < 0.02;
const same = (a: ScreenshotBox, b: ScreenshotBox) => close(a.x, b.x) && close(a.y, b.y) && close(a.width, b.width) && close(a.height, b.height);

/** Capture native geometry for every retained box and text node, independent of markup. */
export function screenshotLayout(scope: Element, pairs: Map<Node, Node>, clip: ScreenshotBox, signal: AbortSignal) {
  const doc = scope.ownerDocument, win = doc.defaultView as Window & typeof globalThis;
  const point = (rect: ScreenshotBox): ScreenshotBox => ({ x: rect.x + win.scrollX - clip.x, y: rect.y + win.scrollY - clip.y, width: rect.width, height: rect.height });
  const styles = new Map<Element, CSSStyleDeclaration>();
  for (const source of pairs.keys()) if (source.nodeType === Node.ELEMENT_NODE) styles.set(source as Element, win.getComputedStyle(source as Element));
  const elements = Array.from(pairs).filter(([source]) => source.nodeType === Node.ELEMENT_NODE && scope.contains(source)).map(([source, clone]) => {
    const element = source as HTMLElement, style = styles.get(element)!;
    const size = (axis: "width" | "height") => {
      let value = parseFloat(style[axis]);
      if (style.boxSizing !== "border-box") for (const edge of axis === "width" ? ["padding-left", "padding-right", "border-left-width", "border-right-width"] : ["padding-top", "padding-bottom", "border-top-width", "border-bottom-width"]) value += parseFloat(style.getPropertyValue(edge)) || 0;
      return value;
    };
    const box = point(element.getBoundingClientRect());
    const inline = /^(block|flow-root|inline-block|table-cell|table-caption|list-item)$/.test(style.display)
      && !Array.from(element.querySelectorAll("*")).some(child => !/^(inline.*|ruby.*|math|contents|none)$/.test(styles.get(child)?.display || "none"));
    const offset = (computed: CSSStyleDeclaration) => ({
      x: computed.position === "static" ? 0 : computed.direction === "rtl" && computed.right !== "auto" ? -(parseFloat(computed.right) || 0) : computed.left !== "auto" ? parseFloat(computed.left) || 0 : -(parseFloat(computed.right) || 0),
      y: computed.position === "static" ? 0 : computed.top !== "auto" ? parseFloat(computed.top) || 0 : -(parseFloat(computed.bottom) || 0),
    });
    const children = Array.from(element.children, child => {
      const computed = styles.get(child)!;
      return { clone: pairs.get(child) as HTMLElement, position: computed.position, float: computed.cssFloat,
        zoom: parseFloat(computed.zoom) || 1, offset: offset(computed) };
    });
    const generated = inline ? ["::before", "::after"].map(pseudo => {
      const computed = win.getComputedStyle(element, pseudo);
      return { pseudo, paint: paintValues(computed), content: computed.content, position: computed.position, float: computed.cssFloat, display: computed.display,
        zoom: parseFloat(computed.zoom) || 1, offset: offset(computed) };
    }).filter(pseudo => !["", "none", "normal"].includes(pseudo.content)) : [];
    return { source: element, clone: clone as HTMLElement, box, paint: paintValues(style), width: style.width, height: style.height, children, generated,
      scaleX: box.width / size("width"), scaleY: box.height / size("height"), inline };
  }).filter(item => item.box.width > 0 && item.box.height > 0);
  const texts = Array.from(pairs).filter(([source]) => source.nodeType === Node.TEXT_NODE && scope.contains(source) && !source.parentElement?.closest("style,script")).map(([source, clone]) => {
    const range = doc.createRange(); range.selectNodeContents(source);
    return { source, clone, rects: Array.from(range.getClientRects(), point).filter(rect => rect.width > 0 && rect.height > 0) };
  }).filter(text => text.rects.length);

  return async (svg: SVGSVGElement) => {
    signal.throwIfAborted();
    const width = svg.style.width, height = svg.style.height;
    svg.style.setProperty("width", clip.width + "px", "important");
    svg.style.setProperty("height", clip.height + "px", "important");
    const host = doc.createElement("div");
    host.style.cssText = "all:initial!important;position:fixed!important;left:0!important;top:0!important;opacity:0!important;pointer-events:none!important;transform-origin:0 0!important";
    host.attachShadow({ mode: "closed" }).append(svg);
    try {
      doc.documentElement.append(host);
      const matrix = svg.getScreenCTM();
      if (matrix) {
        if (matrix.is2D === false) throw new Error("capture-layout-transform");
        host.style.setProperty("transform", new win.DOMMatrix([matrix.a, matrix.b, matrix.c, matrix.d, 0, 0]).inverse().toString(), "important");
      }
      svg.getBoundingClientRect();
      await waitForScreenshot(Promise.resolve(doc.fonts?.ready), signal);
      const box = (element: Element): ScreenshotBox => {
        const origin = svg.getBoundingClientRect(), rect = element.getBoundingClientRect();
        return { x: rect.x - origin.x, y: rect.y - origin.y, width: rect.width, height: rect.height };
      };
      const textRects = (node: Node): ScreenshotBox[] => {
        const origin = svg.getBoundingClientRect(), range = doc.createRange(); range.selectNodeContents(node);
        return Array.from(range.getClientRects(), rect => ({ x: rect.x - origin.x, y: rect.y - origin.y, width: rect.width, height: rect.height })).filter(rect => rect.width > 0 && rect.height > 0);
      };
      for (const item of elements) {
        const actual = box(item.clone);
        for (const dimension of ["width", "height"] as const) if (!close(actual[dimension], item.box[dimension]) && item[dimension].endsWith("px")) item.clone.style.setProperty(dimension, item[dimension], "important");
      }
      for (const item of [...elements].reverse()) {
        if (!item.inline) continue;
        const fragments = texts.filter(text => item.source.contains(text.source));
        if (!fragments.length) continue;
        const bounds = box(item.clone);
        const expected = fragments.flatMap(text => text.rects.map(rect => ({ ...rect, x: rect.x - item.box.x, y: rect.y - item.box.y })));
        const actual = fragments.flatMap(text => textRects(text.clone).map(rect => ({ ...rect, x: rect.x - bounds.x, y: rect.y - bounds.y })));
        if (actual.length !== expected.length) throw new Error("capture-layout-fragments");
        const dx = expected[0].x - actual[0].x, dy = expected[0].y - actual[0].y;
        if (close(dx, 0) && close(dy, 0)) continue;
        if (!actual.every((rect, i) => same({ ...rect, x: rect.x + dx, y: rect.y + dy }, expected[i]))) throw new Error("capture-layout-reflow");
        if (!(item.scaleX > 0 && item.scaleY > 0) || !Number.isFinite(item.scaleX + item.scaleY)) throw new Error("capture-layout-scale");
        const move = (element: HTMLElement, x: number, y: number, isStatic: boolean) => {
          element.style.setProperty("position", "relative", "important");
          element.style.setProperty("left", x + "px", "important"); element.style.setProperty("right", "auto", "important");
          element.style.setProperty("top", y + "px", "important"); element.style.setProperty("bottom", "auto", "important");
          if (isStatic) element.style.setProperty("z-index", "auto", "important");
        };
        // Keep existing element ancestry intact: counters and container queries
        // must not acquire a new scope just to move an inline paint fragment.
        for (const child of Array.from(item.clone.childNodes)) if (child.nodeType === Node.TEXT_NODE) {
          const flow = doc.createElement("reader-capture-text"); child.before(flow); flow.append(child);
          move(flow, dx / item.scaleX, dy / item.scaleY, true);
        }
        for (const child of item.children) {
          if (child.float !== "none" || ["absolute", "fixed"].includes(child.position)) continue;
          if (!["static", "relative"].includes(child.position)) throw new Error("capture-layout-position");
          move(child.clone, child.offset.x + dx / item.scaleX / child.zoom, child.offset.y + dy / item.scaleY / child.zoom, child.position === "static");
        }
        const rules: string[] = [];
        const attribute = "data-reader-flow-" + Math.random().toString(36).slice(2);
        item.clone.setAttribute(attribute, "");
        for (const generated of item.generated) {
          if (generated.float !== "none" || ["absolute", "fixed"].includes(generated.position) || !generated.display.startsWith("inline")) continue;
          if (!["static", "relative"].includes(generated.position)) throw new Error("capture-layout-generated");
          rules.push(":where([" + attribute + "])" + generated.pseudo + "{position:relative!important;left:" + (generated.offset.x + dx / item.scaleX / generated.zoom) + "px!important;right:auto!important;top:" + (generated.offset.y + dy / item.scaleY / generated.zoom) + "px!important;bottom:auto!important}");
        }
        const paint = doc.createElementNS("http://www.w3.org/2000/svg", "style"); paint.textContent = "@layer " + attribute + "{" + rules.join("") + "}"; svg.prepend(paint);
      }
      // No mismatched box or text run is silently accepted or hidden by the mask.
      if (elements.some(item => !same(box(item.clone), item.box)) || texts.some(text => {
        const actual = textRects(text.clone);
        return actual.length !== text.rects.length || actual.some((rect, i) => !same(rect, text.rects[i]));
      })) throw new Error("capture-layout-mismatch");
      for (const item of elements) {
        const actual = paintValues(win.getComputedStyle(item.clone));
        if (!actual.every((value, i) => value === item.paint[i])) throw new Error("capture-paint-mismatch");
        for (const generated of item.generated) {
          const actual = paintValues(win.getComputedStyle(item.clone, generated.pseudo));
          if (!actual.every((value, i) => value === generated.paint[i])) throw new Error("capture-paint-mismatch");
        }
      }
      signal.throwIfAborted();
    } finally {
      host.remove();
      svg.style.setProperty("width", width, "important");
      svg.style.setProperty("height", height, "important");
    }
  };
}
