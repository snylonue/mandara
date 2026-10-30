import { waitForScreenshot } from "./screenshotTask";

interface Box { x: number; y: number; width: number; height: number }
interface Paragraph { id: string; box: Box; rects: Box[]; vertical: boolean; scale: number }

function textRects(node: Element): Box[] {
  const range = node.ownerDocument.createRange();
  range.selectNodeContents(node);
  return Array.from(range.getClientRects()).filter(rect => rect.width > 0 && rect.height > 0);
}

/** Preserve native inline placement when SVG loses inter-paragraph ruby space. */
export function screenshotRuby(signal: AbortSignal) {
  const attribute = "data-reader-ruby-" + Math.random().toString(36).slice(2);
  const paragraphs: Paragraph[] = [];
  let doc: Document | undefined;
  return {
    track(root: Element, nodes: Map<HTMLElement, HTMLElement>) {
      signal.throwIfAborted();
      if (!root.querySelector("ruby")) return;
      for (const [clone, source] of nodes) {
        if (source.nodeType !== Node.ELEMENT_NODE || source.namespaceURI !== "http://www.w3.org/1999/xhtml") continue;
        const style = source.ownerDocument.defaultView!.getComputedStyle(source);
        if (!["block", "flow-root", "table-cell", "table-caption"].includes(style.display)) continue;
        // Keep block structure, positioned descendants, and non-axis-aligned effects intact.
        if (Array.from(source.querySelectorAll("*")).some(child => {
          const childStyle = source.ownerDocument.defaultView!.getComputedStyle(child);
          return !/^(inline.*|ruby.*|contents|none)$/.test(childStyle.display) || ["absolute", "fixed"].includes(childStyle.position);
        })) continue;
        let transformed = false;
        for (let node: Element | null = source; node; node = node.parentElement) {
          const s = source.ownerDocument.defaultView!.getComputedStyle(node);
          if (s.transform !== "none" || (s.rotate && s.rotate !== "none")) transformed = true;
        }
        if (transformed) continue;
        const rects = textRects(source);
        if (!rects.length || clone.textContent !== source.textContent) continue;
        const box = source.getBoundingClientRect();
        const vertical = style.writingMode.startsWith("vertical");
        let size = parseFloat(vertical ? style.width : style.height);
        if (style.boxSizing !== "border-box") {
          const edges = vertical ? ["padding-left", "padding-right", "border-left-width", "border-right-width"] : ["padding-top", "padding-bottom", "border-top-width", "border-bottom-width"];
          size += edges.reduce((sum, edge) => sum + (parseFloat(style.getPropertyValue(edge)) || 0), 0);
        }
        const scale = (vertical ? box.width : box.height) / size;
        if (!(scale > 0) || !Number.isFinite(scale)) continue;
        const id = String(paragraphs.length);
        clone.setAttribute(attribute, id);
        paragraphs.push({ id, box, rects, vertical, scale });
        doc = source.ownerDocument;
      }
    },
    async restore(svgText: string): Promise<string> {
      if (!doc || !paragraphs.length) return svgText;
      signal.throwIfAborted();
      const parsed = new DOMParser().parseFromString(svgText, "image/svg+xml");
      if (parsed.querySelector("parsererror")) throw new Error("capture-ruby-svg");
      const svg = doc.importNode(parsed.documentElement, true);
      const host = doc.createElement("div");
      host.style.cssText = "all:initial!important;position:fixed!important;left:0!important;top:0!important;visibility:hidden!important;opacity:0!important;pointer-events:none!important";
      // The real serialized foreignObject reproduces SVG layout and zoom. Shadow DOM
      // prevents publisher selectors from restyling the frozen clone during measurement.
      host.attachShadow({ mode: "closed" }).append(svg);
      try {
        doc.body.append(host);
        await waitForScreenshot(Promise.resolve(doc.fonts?.ready), signal);
        signal.throwIfAborted();
        for (const paragraph of paragraphs) {
          const block = svg.querySelector<HTMLElement>("[" + attribute + '="' + paragraph.id + '"]');
          if (!block) continue;
          block.removeAttribute(attribute);
          const box = block.getBoundingClientRect();
          const rects = textRects(block);
          if (rects.length !== paragraph.rects.length) continue;
          const dx = paragraph.rects[0].x - paragraph.box.x - (rects[0].x - box.x);
          const dy = paragraph.rects[0].y - paragraph.box.y - (rects[0].y - box.y);
          const close = (a: number, b: number) => Math.abs(a - b) < 0.02;
          if (paragraph.vertical ? !close(dy, 0) : !close(dx, 0)) continue;
          if (close(dx, 0) && close(dy, 0)) continue;
          const matches = (actual: Box[], x: number, y: number) => actual.length === paragraph.rects.length && actual.every((r, i) => {
            const native = paragraph.rects[i];
            return close(r.width, native.width) && close(r.height, native.height)
              && close(r.x - box.x + x, native.x - paragraph.box.x)
              && close(r.y - box.y + y, native.y - paragraph.box.y);
          });
          if (!matches(rects, dx, dy)) continue;
          // Shift the complete inline paint layer, not individual ruby/rt glyphs.
          // The original ruby alignment, overhang, wrapping, opacity, and block box remain.
          // A fresh tag inherits typography instead of matching SnapDOM's tag resets.
          const inline = doc.createElement("reader-screenshot-inline");
          inline.style.cssText = "position:relative;" + (paragraph.vertical ? "left:" + dx / paragraph.scale : "top:" + dy / paragraph.scale) + "px";
          while (block.firstChild) inline.append(block.firstChild);
          block.append(inline);
          const adjusted = textRects(inline);
          if (!matches(adjusted, 0, 0)) {
            while (inline.firstChild) block.insertBefore(inline.firstChild, inline);
            inline.remove();
          }
        }
        signal.throwIfAborted();
        return new XMLSerializer().serializeToString(svg);
      } finally {
        host.remove();
      }
    },
  };
}
