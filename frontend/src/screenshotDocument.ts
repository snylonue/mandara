import { screenshotLayout, type ScreenshotBox } from "./screenshotLayout";
import { screenshotStyles } from "./screenshotStyles";

/** Preserve native CSS, generated content, viewport semantics and full paint context. */
export async function screenshotDocument(scope: HTMLElement, options: {
  signal: AbortSignal; clip: ScreenshotBox; fontEmbedCSS?: string;
  resource: (url: string) => string; css: (value: string) => string;
}): Promise<{ url: string }> {
  const { signal, clip } = options;
  signal.throwIfAborted();
  const doc = scope.ownerDocument, win = doc.defaultView!;
  const html = doc.documentElement.cloneNode(true) as HTMLElement;
  const pairs = new Map<Node, Node>();
  const pair = (source: Node, clone: Node) => {
    pairs.set(source, clone);
    for (let i = 0; i < source.childNodes.length; i++) pair(source.childNodes[i], clone.childNodes[i]);
  };
  pair(doc.documentElement, html);
  const elements = Array.from(pairs).filter(([source]) => source.nodeType === Node.ELEMENT_NODE).map(([source, clone]) => [source as Element, clone as Element] as const);
  screenshotStyles(doc, new Map(elements));
  const restoreLayout = screenshotLayout(scope, pairs, clip, signal);
  for (const [source, clone] of elements) {
    if (["script", "meta", "link", "iframe", "object", "embed", "form"].includes(source.localName)) { clone.remove(); continue; }
    if (source.localName === "style") { clone.textContent = options.css(clone.textContent || ""); continue; }
    if (clone.hasAttribute("style")) clone.setAttribute("style", options.css(clone.getAttribute("style")!));
    const target = clone as HTMLElement, style = win.getComputedStyle(source);
    const xml = "http://www.w3.org/XML/1998/namespace";
    const language = source.getAttributeNS(xml, "lang") || source.getAttribute("lang");
    if (clone.hasAttribute("xml:lang") && !clone.hasAttributeNS(xml, "lang")) clone.removeAttribute("xml:lang");
    if (language) clone.setAttributeNS(xml, "xml:lang", language);
    for (const attribute of Array.from(source.attributes)) {
      if (attribute.namespaceURI || !attribute.name.includes(":")) continue;
      const prefix = attribute.name.split(":")[0];
      if (prefix === "xml" || prefix === "xmlns" || html.hasAttribute("xmlns:" + prefix)) continue;
      html.setAttributeNS("http://www.w3.org/2000/xmlns/", "xmlns:" + prefix, source.lookupNamespaceURI(prefix) || "urn:reader-screenshot:" + prefix);
    }
    // Hidden ancestors retain layout and effects; only the chosen paint tree is visible.
    target.style.setProperty("visibility", scope.contains(source) ? style.visibility : "hidden", "important");
    if (source.contains(scope) && !scope.contains(source)) {
      target.style.setProperty("overflow", "visible", "important");
      target.style.setProperty("clip", "auto", "important");
      target.style.setProperty("clip-path", "none", "important");
    }
    if (source === doc.documentElement || source === doc.body) target.style.setProperty("width", style.width, "important");
    // Do not introduce classic scrollbars into a source with overlay scrollbars.
    if (["auto", "scroll"].includes(style.overflowY) && source.namespaceURI === "http://www.w3.org/1999/xhtml"
      && (source as HTMLElement).offsetWidth - source.clientWidth - (parseFloat(style.borderLeftWidth) || 0) - (parseFloat(style.borderRightWidth) || 0) < 1) target.style.setProperty("scrollbar-width", "none", "important");
    if (source.localName === "img") {
      const chosen = options.resource((source as HTMLImageElement).currentSrc || source.getAttribute("src") || "");
      if (chosen) { clone.setAttribute("src", chosen); clone.removeAttribute("srcset"); }
    }
    for (const name of ["href", "xlink:href"]) {
      const value = clone.getAttribute(name);
      if (!value) continue;
      const resource = options.resource(value);
      if (resource === value) continue;
      clone.removeAttribute(name);
      if (name === "xlink:href") clone.setAttributeNS("http://www.w3.org/1999/xlink", name, resource);
      else clone.setAttribute(name, resource);
    }
  }
  html.style.setProperty("overflow", "visible", "important");
  html.style.setProperty("scrollbar-gutter", "auto", "important");
  const svg = doc.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("width", String(win.innerWidth));
  svg.setAttribute("height", String(win.innerHeight));
  svg.setAttribute("viewBox", [clip.x, clip.y, clip.width, clip.height].join(" "));
  svg.setAttribute("preserveAspectRatio", "none");
  const language = doc.documentElement.getAttribute("lang") || win.frameElement?.closest("[lang]")?.getAttribute("lang") || win.navigator.language;
  svg.setAttributeNS("http://www.w3.org/XML/1998/namespace", "xml:lang", language);
  svg.style.cssText = "all:initial!important;width:" + win.innerWidth + "px!important;height:" + win.innerHeight + "px!important;font-size:" + win.getComputedStyle(doc.documentElement).fontSize + "!important";
  const rootStyle = win.getComputedStyle(doc.documentElement);
  for (const property of ["writing-mode", "direction"]) svg.style.setProperty(property, rootStyle.getPropertyValue(property), "important");
  const object = doc.createElementNS(svg.namespaceURI, "foreignObject");
  for (const property of ["writing-mode", "direction"]) (object as SVGForeignObjectElement).style.setProperty(property, rootStyle.getPropertyValue(property), "important");
  object.setAttribute("width", String(win.innerWidth));
  object.setAttribute("height", String(win.innerHeight));
  (object as SVGForeignObjectElement).style.overflow = "visible";
  const fonts = doc.createElement("style");
  fonts.textContent = options.fontEmbedCSS || "";
  object.append(html, fonts); svg.append(object);
  await restoreLayout(svg);
  signal.throwIfAborted();
  return { url: "data:image/svg+xml;charset=utf-8," + encodeURIComponent(new XMLSerializer().serializeToString(svg)) };
}
