// @vitest-environment happy-dom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import "../../i18n";
import i18n from "../../i18n";
import { PreviewApp } from "./PreviewApp";
import { App } from "../../App";
import { api, unwrap } from "../../api/client";
import { useNavStore } from "../../stores/navStore";

for (const proto of [Element.prototype, HTMLElement.prototype]) Reflect.deleteProperty(proto, "animate");
afterEach(() => {
  cleanup();
  window.history.replaceState(null, "", "/");
  Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
});
beforeEach(async () => {
  const settings = unwrap(await api.settingsGet());
  unwrap(await api.settingsSet({ ...settings, language: "en" }));
  await i18n.changeLanguage("en");
  useNavStore.setState({
    section: "play",
    openInstance: null,
    libraryTab: "mine",
  });
});
function renderPreview() {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return render(
    <QueryClientProvider client={client}>
      <PreviewApp />
    </QueryClientProvider>,
  );
}
describe("Private 1.7 preview", () => {
  it("preserves every existing navigation section and the header around an optional new panel", async () => {
    window.history.replaceState(null, "", "/?preview=1");
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    render(
      <QueryClientProvider client={client}>
        <App />
      </QueryClientProvider>,
    );
    const sidebar = await screen.findByTestId("sidebar");
    for (const section of ["Play", "Instances", "Multiplayer", "VPN", "Chat", "Skins", "Accounts", "Settings"]) {
      expect(within(sidebar).getByRole("button", { name: section })).toBeTruthy();
    }
    expect(await screen.findByRole("heading", { level: 1, name: "Play" })).toBeTruthy();
    expect(await api.appVersion()).toBe("1.7.0-preview");
    expect(unwrap(await api.updateCheck())).toBeNull();
    expect(screen.getByText(/1\.7\.0-preview/)).toBeTruthy();
    fireEvent.click(within(sidebar).getByRole("button", { name: "New in 1.7.0" }));
    expect(await screen.findByRole("tab", { name: "Instances and updates" })).toBeTruthy();
    expect(screen.getByRole("button", { name: /Tasks/ })).toBeTruthy();
    fireEvent.click(within(sidebar).getByRole("button", { name: "Play" }));
    expect(await screen.findByRole("heading", { level: 1, name: "Play" })).toBeTruthy();
    await waitFor(() => expect(screen.queryByRole("tab", { name: "Instances and updates" })).toBeNull());
  });
  it("does not enable the browser preview inside a native window", async () => {
    window.history.replaceState(null, "", "/?preview=1");
    Reflect.set(window, "__TAURI_INTERNALS__", {});
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    render(
      <QueryClientProvider client={client}>
        <App />
      </QueryClientProvider>,
    );
    expect(await screen.findByTestId("sidebar")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "New in 1.7.0" })).toBeNull();
  });
  it("requires confirmation and cleanup before an active sample task disappears", async () => {
    renderPreview();
    fireEvent.click(screen.getByRole("tab", { name: "Tasks" }));
    const task = screen.getByRole("heading", { name: "Downloading Fabulously Optimized" }).closest("li");
    if (!task) throw new Error("Missing sample task");
    fireEvent.click(within(task).getByRole("button", { name: "Pause" }));
    expect(within(task).getByText("Paused")).toBeTruthy();
    fireEvent.click(within(task).getByRole("button", { name: "Remove" }));
    expect(screen.getByRole("dialog", { name: "Remove active task?" })).toBeTruthy();
    expect(screen.getByRole("heading", { name: "Downloading Fabulously Optimized" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Stop and remove" }));
    expect(await screen.findByText("Stopping and cleaning up…")).toBeTruthy();
    await waitFor(
      () =>
        expect(
          screen.queryByRole("heading", {
            name: "Downloading Fabulously Optimized",
          }),
        ).toBeNull(),
      { timeout: 2500 },
    );
  });
  it("reviews simulated cleanup and protects worlds before changing the sample counter", async () => {
    renderPreview();
    fireEvent.click(screen.getByRole("tab", { name: "Storage" }));
    expect(screen.queryByRole("button", { name: "Review cleanup" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Show sample scan" }));
    expect(screen.getByText("Worlds, instances and backups are excluded from cleanup")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Review cleanup" }));
    expect(screen.getByRole("dialog", { name: "Review cleanup" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Show simulated cleanup result" }));
    expect(await screen.findByText("0.0")).toBeTruthy();
    expect(screen.getByText(/Nothing was deleted from the real disk/)).toBeTruthy();
  });
});
