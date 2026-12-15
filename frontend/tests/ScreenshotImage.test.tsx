import { fireEvent } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { screenshotDocument } from "../src/screenshotDocument";
import { rasterizeScreenshot, waitForScreenshotImage } from "../src/screenshotImage";

vi.mock("../src/screenshotDocument", () => ({ screenshotDocument: vi.fn() }));
const images: HTMLImageElement[] = [];
const draw = vi.fn();
const clip = vi.fn();
const rect = vi.fn();
const fill = vi.fn();
const save = vi.fn(), restore = vi.fn();
const compositions: string[] = [];
beforeEach(() => {
  vi.useFakeTimers();
  images.length = 0;
  draw.mockReset(); compositions.length = 0;
  vi.mocked(screenshotDocument).mockResolvedValue({ url: "data:image/svg+xml,%3Csvg%2F%3E" });
  vi.stubGlobal("Image", class {
    constructor() {
      const image = document.createElement("img");
      images.push(image);
      return image;
    }
  });
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({ drawImage: draw, beginPath: vi.fn(), rect, clip, fillRect: fill, save, restore, set globalCompositeOperation(value: string) { compositions.push(value); } } as unknown as CanvasRenderingContext2D);
});
afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); vi.clearAllMocks(); vi.useRealTimers(); });

// Once an SVG loads it must be drawable even on browsers where decode rejects or never settles.
it.each(["reject", "pending"])("draws a loaded SVG without calling a %s decode promise", async mode => {
  const controller = new AbortController();
  const rendering = rasterizeScreenshot(document.createElement("div"), { width: 390, height: 120, signal: controller.signal, fontEmbedCSS: "@font-face{}" });
  await vi.waitFor(() => expect(images).toHaveLength(1));
  const image = images[0];
  const decode = vi.fn(() => mode === "reject" ? Promise.reject(new DOMException("Cannot decode SVG", "EncodingError")) : new Promise<void>(() => {}));
  image.decode = decode;
  fireEvent.load(image);
  await vi.runAllTimersAsync();
  const canvas = await rendering;
  expect([canvas.width, canvas.height]).toEqual([780, 240]);
  expect(draw).toHaveBeenCalledWith(image, 0, 0, 780, 240);
  expect(decode).not.toHaveBeenCalled();
  expect(image.getAttribute("src")).toBeNull();
  expect(vi.getTimerCount()).toBe(0);
  const options = vi.mocked(screenshotDocument).mock.lastCall![1]!;
  expect(options.fontEmbedCSS).toBe("@font-face{}");
  expect(canvas.style.width).toBe("390px");
});

// Drawing a loaded image cannot depend on a frame callback that a background tab may suspend.
it("does not wait for a throttled animation frame", async () => {
  vi.spyOn(window, "requestAnimationFrame").mockReturnValue(123);
  const cancel = vi.spyOn(window, "cancelAnimationFrame");
  const rendering = rasterizeScreenshot(document.createElement("div"), { width: 390, height: 120, signal: new AbortController().signal });
  await vi.waitFor(() => expect(images).toHaveLength(1));
  fireEvent.load(images[0]);
  await vi.advanceTimersByTimeAsync(50);
  await rendering;
  expect(draw).toHaveBeenCalledOnce();
  expect(cancel).toHaveBeenCalledWith(123);
});

// Aborting before load must reject promptly and detach the temporary SVG from the image.
it("aborts an image load immediately and releases its SVG source", async () => {
  const controller = new AbortController();
  const rendering = rasterizeScreenshot(document.createElement("div"), { width: 390, height: 120, signal: controller.signal });
  await vi.waitFor(() => expect(images).toHaveLength(1));
  const reason = new Error("cancelled");
  controller.abort(reason);
  await expect(rendering).rejects.toBe(reason);
  // Check cleanup even if a browser delivers a queued load after cancellation.
  fireEvent.load(images[0]);
  expect(images[0].getAttribute("src")).toBeNull();
  expect(draw).not.toHaveBeenCalled();
  expect(vi.getTimerCount()).toBe(0);
});

// An image error event must settle the render promise even when no load event follows.
it("rejects failed images rather than leaving their promise pending", async () => {
  const rendering = rasterizeScreenshot(document.createElement("div"), { width: 390, height: 120, signal: new AbortController().signal });
  const rejected = expect(rendering).rejects.toThrow("image-load");
  await vi.waitFor(() => expect(images).toHaveLength(1));
  fireEvent.error(images[0]);
  await rejected;
  expect(images[0].getAttribute("src")).toBeNull();
  expect(draw).not.toHaveBeenCalled();
});

// Already complete images need a natural-size check to distinguish a cache hit from a broken image.
it("recognizes cached book images without decode, including broken ones", async () => {
  const image = document.createElement("img");
  Object.defineProperties(image, { complete: { value: true }, naturalWidth: { configurable: true, value: 20 } });
  image.decode = vi.fn(() => new Promise(() => {}));
  await waitForScreenshotImage(image, new AbortController().signal);
  expect(image.decode).not.toHaveBeenCalled();
  Object.defineProperty(image, "naturalWidth", { value: 0 });
  await expect(waitForScreenshotImage(image, new AbortController().signal)).rejects.toThrow("image-load");
});

// Cancellation during serialization must prevent subsequent allocation of a raster image.
it("cancels pending SVG serialization before allocating an image", async () => {
  vi.mocked(screenshotDocument).mockImplementationOnce(() => new Promise(() => {}));
  const controller = new AbortController();
  const rendering = rasterizeScreenshot(document.createElement("div"), { width: 390, height: 120, signal: controller.signal });
  const reason = new Error("cancelled");
  const rejected = expect(rendering).rejects.toBe(reason);
  controller.abort(reason);
  await rejected;
  expect(images).toHaveLength(0);
});

// Long passages retain their CSS dimensions even when the backing bitmap must be downscaled.
it("preserves CSS geometry while bounding actual canvas allocation", async () => {
  const rendering = rasterizeScreenshot(document.createElement("div"), { width: 772, height: 11000, signal: new AbortController().signal });
  await vi.waitFor(() => expect(images).toHaveLength(1)); fireEvent.load(images[0]); await vi.runAllTimersAsync();
  const canvas = await rendering;
  expect(canvas.width * canvas.height).toBeLessThanOrEqual(16000000);
  expect(Math.max(canvas.width, canvas.height)).toBeLessThanOrEqual(16384);
  expect(canvas.style.width).toBe("772px"); expect(canvas.style.height).toBe("11000px");
});

// Paint the background before clipping, then replace selected pixels without blending the passage twice.
it("keeps backgrounds outside the foreground mask and replaces translucent selected pixels", async () => {
  vi.mocked(screenshotDocument).mockResolvedValueOnce({ url: "data:image/svg+xml,foreground", backgroundUrl: "data:image/svg+xml,background" });
  const node = document.createElement("div");
  const rendering = rasterizeScreenshot(node, { width: 90, height: 30, signal: new AbortController().signal, clip: { x: 50, y: 80, width: 90, height: 30 }, mask: [{ x: 10, y: 2, width: 40, height: 20 }], backdrop: ["rgb(20, 30, 40)"] });
  await vi.waitFor(() => expect(images).toHaveLength(2)); images.forEach(image => fireEvent.load(image)); await vi.runAllTimersAsync(); await rendering;
  expect(draw.mock.calls.map(call => call[0])).toEqual([images[1], images[0]]);
  expect(draw.mock.invocationCallOrder[0]).toBeLessThan(clip.mock.invocationCallOrder[0]);
  expect(compositions).toEqual(["copy", "destination-over", "source-over"]);
  expect(restore.mock.invocationCallOrder[0]).toBeGreaterThan(draw.mock.invocationCallOrder[1]);
  expect(fill.mock.invocationCallOrder[0]).toBeGreaterThan(restore.mock.invocationCallOrder[0]);
  expect(fill).toHaveBeenCalledOnce();
  expect(images.every(image => !image.hasAttribute("src"))).toBe(true);
  expect(rect).toHaveBeenCalledWith(20, 4, 80, 40); expect(clip).toHaveBeenCalledOnce();
  expect(fill).toHaveBeenCalledWith(0, 0, 180, 60);
  const options = vi.mocked(screenshotDocument).mock.lastCall![1]!;
  expect(options.clip).toEqual({ x: 50, y: 80, width: 90, height: 30 });
  expect(options.background).toBe(true);
  expect(options.signal).toBeInstanceOf(AbortSignal);
});

// If the background pass fails or is cancelled, release both image sources, including the foreground.
it.each(["abort", "error"])("releases both paint passes after background %s", async mode => {
  vi.mocked(screenshotDocument).mockResolvedValueOnce({ url: "data:image/svg+xml,foreground", backgroundUrl: "data:image/svg+xml,background" });
  const controller = new AbortController();
  const rendering = rasterizeScreenshot(document.createElement("div"), { width: 90, height: 30, signal: controller.signal, mask: [] });
  const rejected = expect(rendering).rejects.toThrow(mode === "abort" ? "cancelled" : "image-load");
  await vi.waitFor(() => expect(images).toHaveLength(2));
  fireEvent.load(images[0]);
  if (mode === "abort") controller.abort(new Error("cancelled"));
  else fireEvent.error(images[1]);
  await rejected;
  expect(images.every(image => !image.hasAttribute("src"))).toBe(true);
  expect(draw).not.toHaveBeenCalled(); expect(vi.getTimerCount()).toBe(0);
});

// Use resolved resource identities in the export without rewriting the reader's live URLs.
it("passes canonical resource URLs without mutating the live source", async () => {
  const node = document.createElement("div"); node.innerHTML = '<svg><image href="/api/images/pic"/></svg>';
  const rendering = rasterizeScreenshot(node, { width: 20, height: 20, signal: new AbortController().signal, images: new Map([[location.origin + "/api/images/pic", "data:image/png;base64,AAAA"]]) });
  await vi.waitFor(() => expect(images).toHaveLength(1));
  const options = vi.mocked(screenshotDocument).mock.lastCall![1];
  expect(options.resource("/api/images/pic")).toBe("data:image/png;base64,AAAA");
  expect(options.resource("#gradient")).toBe("#gradient");
  expect(options.resource("data:image/png;base64,BBBB")).toBe("data:image/png;base64,BBBB");
  expect(node.querySelector("image")!.getAttribute("href")).toBe("/api/images/pic");
  fireEvent.load(images[0]); await vi.runAllTimersAsync(); await rendering;
});

// Serialization failures must surface before the renderer attempts to load an invalid output image.
it.each(["capture-layout-mismatch", "capture-image-fetch-failed"])("rejects %s before allocating an output image", async message => {
  vi.mocked(screenshotDocument).mockRejectedValueOnce(new Error(message));
  const source = document.createElement("p"); source.textContent = "原始正文";
  const original = source.outerHTML;
  await expect(rasterizeScreenshot(source, { width: 120, height: 30, signal: new AbortController().signal })).rejects.toThrow(message);
  expect(source.outerHTML).toBe(original);
  expect(images).toHaveLength(0); expect(draw).not.toHaveBeenCalled();
});

// Embed actual stylesheet URLs but leave lookalike text in comments and generated strings untouched.
it("embeds CSS resources without changing comments or literal generated text", async () => {
  const node = document.createElement("div");
  const url = location.origin + "/api/images/chosen";
  const rendering = rasterizeScreenshot(node, { width: 20, height: 20, signal: new AbortController().signal, images: new Map([[url, "data:image/png;base64,AAAA"]]) });
  await vi.waitFor(() => expect(images).toHaveLength(1));
  const options = vi.mocked(screenshotDocument).mock.lastCall![1];
  const css = options.css('.p{background:url("' + url + '")}.p::before{content:"url(' + url + ')"}/* url(' + url + ') */');
  expect(css).toContain('background:url("data:image/png;base64,AAAA")');
  expect(css).toContain('content:"url(' + url + ')"');
  expect(css).toContain('/* url(' + url + ') */');
  fireEvent.load(images[0]); await vi.runAllTimersAsync(); await rendering;
});
