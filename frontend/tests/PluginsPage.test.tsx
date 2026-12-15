import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { api, ApiError } from "../src/api";
import { ToastProvider } from "../src/components/toast";
import { PluginsPage } from "../src/pages/PluginsPage";
import type { PluginInstance, PluginInstanceInUse } from "../src/types";

vi.mock(import("../src/api"), async (original) => ({ ...await original(), api: vi.fn() }));

// A plugin can be in use solely through book metadata, even when it supplies no editions.
it("reports metadata references when deletion is blocked without any files", async () => {
  const user = userEvent.setup();
  const instance: PluginInstance = {
    id: "20996766974d400b88cfbc0df90e1580", name: "书目源", wasm_file: "demo.wasm",
    enabled: true, metadata: { status: "failed" },
  };
  const conflict: PluginInstanceInUse = { error: "in use", files: [], books: ["a", "b"], series: ["s"] };
  vi.mocked(api).mockImplementation(async (path, init) => {
    if (path === "/plugins") return [instance];
    if (path === "/plugins/wasm-files") return [];
    if (path === `/plugins/instances/${instance.id}` && init?.method === "DELETE") {
      throw new ApiError(409, conflict.error, conflict);
    }
    throw new Error(`Unexpected API call: ${path}`);
  });
  const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
  try {
    render(<ToastProvider><PluginsPage /></ToastProvider>);
    await user.click(await screen.findByRole("button", { name: "删除" }));
    expect(await screen.findByText(/无法删除「书目源」.*0 项书籍内容.*2 条书目.*1 个系列/)).toBeTruthy();
    expect(screen.getByText("书目源")).toBeTruthy();
  } finally {
    confirm.mockRestore();
  }
});

// An unreadable plugin must not look like a successfully inspected instance with no operations.
it("distinguishes a failed metadata read from a loaded instance without capabilities", async () => {
  const loaded: PluginInstance = {
    id: "empty",
    name: "空插件",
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
    name: "我的书源",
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
  expect(within(failedCard).getByText("我的书源", { selector: ".file-label" })).toBeTruthy();
  expect(within(failedCard).getByRole("button", { name: "删除" })).toBeTruthy();
});

// When two instances share a visible name, only the UUID identifies the intended rename target.
it("registers by display name and renames only the selected duplicate by UUID", async () => {
  const user = userEvent.setup();
  const instance: PluginInstance = {
    id: "20996766974d400b88cfbc0df90e1580", name: "来源 #1", wasm_file: "demo.wasm",
    enabled: true, metadata: { status: "failed" },
  };
  const instances = [instance];
  const otherId = "b892cc7fd5da48099a6765859e5c3a73";
  vi.mocked(api).mockImplementation(async (path, init) => {
    if (path === "/plugins") return [...instances];
    if (path === "/plugins/wasm-files") return [instance.wasm_file];
    if (init?.method === "POST") {
      instances.push({ ...instance, id: otherId });
      return instances[1];
    }
    if (init?.method === "PATCH") return;
    throw new Error(`Unexpected API call: ${path}`);
  });
  render(<PluginsPage />);
  await user.selectOptions(screen.getByRole("combobox"), await screen.findByRole("option", { name: "demo.wasm" }));
  await user.type(screen.getByLabelText("实例名称"), "来源 #1");
  await user.click(screen.getByRole("button", { name: "注册" }));
  expect(api).toHaveBeenCalledWith("/plugins/instances", {
    method: "POST", body: JSON.stringify({ name: "来源 #1", wasm_file: "demo.wasm" }),
  });
  await waitFor(() => expect(screen.getAllByText("来源 #1")).toHaveLength(2));
  const card = screen.getAllByText("来源 #1")[1].closest<HTMLElement>(".file-card")!;
  await user.click(within(card).getByRole("button", { name: "重命名" }));
  const input = within(card).getByLabelText("新实例名称");
  await user.clear(input);
  await user.type(input, "新名称 / ?{Enter}");
  expect(api).toHaveBeenCalledWith(`/plugins/instances/${otherId}`, {
    method: "PATCH", body: JSON.stringify({ name: "新名称 / ?" }),
  });
  expect(await within(card).findByText("新名称 / ?")).toBeTruthy();
  expect(screen.getByText("来源 #1")).toBeTruthy();
  expect(screen.queryByText(otherId)).toBeNull();
});
