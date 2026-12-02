// @vitest-environment happy-dom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import { api, unwrap } from "../../api/client";
import i18n from "../../i18n";
import { BackupsDialog } from "../instances/BackupsDialog";
import { StorageSection } from "../settings/StorageSection";
import { CrashDiagnostics } from "../play/CrashDiagnostics";
import { ConnectionDiagnostics } from "../vpn/ConnectionDiagnostics";
import { useTaskStore } from "../../stores/taskStore";

const calls = vi.hoisted(() => ({
  instanceBackupCreate: vi.fn(),
  instanceBackupRestore: vi.fn(),
  systemStorageScan: vi.fn(),
  systemStorageClean: vi.fn(),
  instanceDiagnose: vi.fn(),
  instanceDiagnosticsExport: vi.fn(),
  vpnDiagnose: vi.fn(),
}));
vi.mock("../../api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../api/client")>();
  for (const [name, spy] of Object.entries(calls))
    spy.mockImplementation((...args: unknown[]) => {
      const command = Reflect.get(actual.api, name) as (...values: unknown[]) => unknown;
      return command(...args);
    });
  return {
    ...actual,
    api: new Proxy(actual.api, {
      get(target, key) {
        return typeof key === "string" && key in calls ? calls[key as keyof typeof calls] : Reflect.get(target, key);
      },
    }),
  };
});
for (const proto of [Element.prototype, HTMLElement.prototype]) Reflect.deleteProperty(proto, "animate");
afterEach(cleanup);
beforeEach(async () => {
  vi.clearAllMocks();
  useTaskStore.getState().reset();
  await i18n.changeLanguage("en");
});
function show(children: ReactNode) {
  return render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      {children}
    </QueryClientProvider>,
  );
}

describe("Native maintenance controls", () => {
  it("creates a world backup with explicit scope and confirms before restoring", async () => {
    const instance = unwrap(await api.instanceList()).find((item) => item.id === "inst-fabric");
    if (!instance) throw new Error("Missing fixture");
    show(<BackupsDialog instance={instance} onClose={() => {}} />);
    await screen.findByText("There are no backups of this type yet.");
    fireEvent.click(screen.getByRole("tab", { name: "Worlds" }));
    fireEvent.click(screen.getByRole("button", { name: "Create backup" }));
    const confirm = screen.getByRole("dialog", { name: "Create a backup?" });
    expect(calls.instanceBackupCreate).not.toHaveBeenCalled();
    fireEvent.click(within(confirm).getByRole("button", { name: "Create backup" }));
    await waitFor(() =>
      expect(calls.instanceBackupCreate).toHaveBeenCalledWith("inst-fabric", "worlds", expect.any(Object)),
    );
    const restore = await screen.findByRole("button", { name: "Restore" }, { timeout: 4000 });
    fireEvent.click(restore);
    const restoring = screen.getByRole("dialog", { name: "Restore the selected backup?" });
    expect(calls.instanceBackupRestore).not.toHaveBeenCalled();
    fireEvent.click(within(restoring).getByRole("button", { name: "Restore" }));
    await waitFor(() =>
      expect(calls.instanceBackupRestore).toHaveBeenCalledWith("inst-fabric", expect.any(String), expect.any(Object)),
    );
    await screen.findByText("Restore completed", {}, { timeout: 4000 });
  });

  it("never permits world cleanup and only submits confirmed allowed categories with a scan id", async () => {
    calls.systemStorageScan.mockResolvedValueOnce({
      status: "ok",
      data: {
        scanId: "checked-plan",
        categories: [
          { id: "instances", bytes: 100, files: 1, cleanable: true },
          { id: "cache", bytes: 40, files: 1, cleanable: true },
        ],
      },
    });
    calls.systemStorageClean.mockResolvedValueOnce({ status: "ok", data: "cleanup-test" });
    show(<StorageSection />);
    expect(calls.systemStorageScan).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Scan storage" }));
    const worlds = await screen.findByRole("checkbox", { name: /Instances and worlds/ });
    expect(worlds.hasAttribute("disabled")).toBe(true);
    fireEvent.click(screen.getByRole("checkbox", { name: "Cache" }));
    fireEvent.click(screen.getByRole("button", { name: /Review cleanup/ }));
    expect(calls.systemStorageClean).not.toHaveBeenCalled();
    fireEvent.click(
      within(screen.getByRole("dialog", { name: "Clean old files?" })).getByRole("button", { name: "Clean old files" }),
    );
    await waitFor(() =>
      expect(calls.systemStorageClean).toHaveBeenCalledWith("checked-plan", ["cache"], expect.any(Object)),
    );
  });

  it("renders real diagnostic findings and the actual sanitized report returned by IPC", async () => {
    calls.instanceDiagnose.mockResolvedValueOnce({
      status: "ok",
      data: [
        {
          code: "java",
          titleKey: "diagnostics.findings.java.title",
          descriptionKey: "diagnostics.findings.java.description",
          actionKey: "diagnostics.findings.java.action",
        },
      ],
    });
    calls.instanceDiagnosticsExport.mockResolvedValueOnce({ status: "ok", data: "Launch report\nUser: [REDACTED]" });
    show(<CrashDiagnostics id="inst-fabric" />);
    fireEvent.click(screen.getByRole("button", { name: "Check failure cause" }));
    expect(await screen.findByText("Java version may be incompatible")).toBeTruthy();
    expect(calls.instanceDiagnose).toHaveBeenCalledWith("inst-fabric");
    fireEvent.click(screen.getByRole("button", { name: "Prepare report" }));
    expect(((await screen.findByRole("textbox", { name: "Prepared report" })) as HTMLTextAreaElement).value).toBe(
      "Launch report\nUser: [REDACTED]",
    );
  });

  it("only runs connection checks on request and does not claim sharing compatibility", async () => {
    show(<ConnectionDiagnostics />);
    expect(calls.vpnDiagnose).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Check connection" }));
    expect(
      await screen.findByText(/TUN compatibility with Windows hotspot or connection sharing is not verified here/),
    ).toBeTruthy();
    expect(calls.vpnDiagnose).toHaveBeenCalledTimes(1);
  });
});
