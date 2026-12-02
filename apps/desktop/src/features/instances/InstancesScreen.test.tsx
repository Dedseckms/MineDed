// @vitest-environment happy-dom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "../../i18n";
import i18n from "../../i18n";
import { useNavStore } from "../../stores/navStore";
import { InstancesScreen } from "./InstancesScreen";

const { openDir } = vi.hoisted(() => ({ openDir: vi.fn() }));
vi.mock("../../api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../api/client")>();
  return {
    ...actual,
    api: new Proxy(actual.api, {
      get(target, key) {
        return key === "instanceOpenDir" ? openDir : Reflect.get(target, key);
      },
    }),
  };
});
for (const proto of [Element.prototype, HTMLElement.prototype]) Reflect.deleteProperty(proto, "animate");
afterEach(cleanup);
beforeEach(async () => {
  openDir.mockReset();
  await i18n.changeLanguage("en");
  useNavStore.setState({ openInstance: null, libraryTab: "mine" });
});
function renderLibrary() {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return render(
    <QueryClientProvider client={client}>
      <InstancesScreen />
    </QueryClientProvider>,
  );
}
function fabricCard() {
  const card = screen.getByRole("button", { name: "Fabric 1.21.1" }).closest(".shell-panel");
  if (!card) throw new Error("Missing instance card");
  return card as HTMLElement;
}
describe("Instance folder action", () => {
  it("opens the game directory instead of expanding a path, and prevents duplicate clicks while pending", async () => {
    let finish: ((value: { status: "ok"; data: null }) => void) | undefined;
    openDir.mockImplementation(
      () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    );
    renderLibrary();
    await screen.findByRole("button", { name: "Fabric 1.21.1" });
    const card = fabricCard();
    fireEvent.click(within(card).getByRole("button", { name: "Folder" }));
    await waitFor(() => expect(openDir).toHaveBeenCalledWith("inst-fabric", null));
    expect(within(card).getByRole("button", { name: "Folder" }).hasAttribute("disabled")).toBe(true);
    expect(within(card).getByRole("button", { name: "Path" }).getAttribute("aria-expanded")).toBe("false");
    finish?.({ status: "ok", data: null });
    await waitFor(() =>
      expect(within(card).getByRole("button", { name: "Folder" }).hasAttribute("disabled")).toBe(false),
    );
    fireEvent.click(within(card).getByRole("button", { name: "Path" }));
    expect(await within(card).findByRole("button", { name: "Copy" })).toBeTruthy();
  });
  it("shows a file-manager failure without deleting or changing the instance", async () => {
    openDir.mockResolvedValue({
      status: "error",
      error: { code: "io", message: "file manager unavailable", details: null },
    });
    renderLibrary();
    await screen.findByRole("button", { name: "Fabric 1.21.1" });
    fireEvent.click(within(fabricCard()).getByRole("button", { name: "Folder" }));
    expect(await within(fabricCard()).findByRole("alert")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Fabric 1.21.1" })).toBeTruthy();
  });
});
