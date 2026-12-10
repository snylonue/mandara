import { render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { api } from "../src/api";
import { PluginsPage } from "../src/pages/PluginsPage";
import type { PluginInstance } from "../src/types";

vi.mock("../src/api", () => ({ api: vi.fn() }));

it("distinguishes a failed metadata read from a loaded instance without capabilities", async () => {
  const loaded: PluginInstance = {
    id: "empty",
    wasm_file: "empty.wasm",
    enabled: false,
    metadata: {
      status: "loaded",
      name: "空插件",
      capabilities: [],
      source_info: { kind: "", id_kind: "" },
    },
  };
  const failed: PluginInstance = {
    id: "missing",
    wasm_file: "missing.wasm",
    enabled: true,
    metadata: { status: "failed" },
  };
  vi.mocked(api).mockImplementation(async (path) => {
    if (path === "/plugins") return [loaded, failed];
    if (path === "/plugins/wasm-files") return [loaded.wasm_file];
    throw new Error(`Unexpected API call: ${path}`);
  });

  render(<PluginsPage />);

  const loadedCard = (await screen.findByText("插件信息已读取")).closest<HTMLElement>(".file-card")!;
  expect(within(loadedCard).getByText("空插件")).toBeTruthy();
  expect(within(loadedCard).getByText("已停用")).toBeTruthy();
  const failedCard = screen.getByText("插件信息读取失败").closest<HTMLElement>(".file-card")!;
  expect(within(failedCard).getByText("已启用")).toBeTruthy();
  expect(within(failedCard).getByText("missing.wasm", { selector: ".file-label" })).toBeTruthy();
  expect(within(failedCard).getByRole("button", { name: "删除" })).toBeTruthy();
});
