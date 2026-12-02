// @vitest-environment happy-dom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import type { ReactNode } from "react";
import { api, loadMocks, unwrap } from "../../api/client";
import { createTaskChannel } from "../../api/channel";
import i18n from "../../i18n";
import { type TaskView } from "../../lib/tasks";
import { useTaskStore, useTaskView } from "../../stores/taskStore";
import { TaskProgress } from "./TaskProgress";

for (const proto of [Element.prototype, HTMLElement.prototype]) Reflect.deleteProperty(proto, "animate");
afterEach(cleanup);
beforeEach(async () => {
  useTaskStore.getState().reset();
  await i18n.changeLanguage("en");
});
function View({ id }: { id: string }) {
  const task = useTaskView(id);
  return task ? <TaskProgress task={task} /> : null;
}
function show(component: ReactNode) {
  return render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      {component}
    </QueryClientProvider>,
  );
}
describe("Task controls", () => {
  it("pauses, resumes and waits for cancellation cleanup before removal, then rejects late events", async () => {
    const mocks = await loadMocks();
    const unsubscribe = mocks.mockBus.on("tasksChanged", (rows) => useTaskStore.getState().syncSummaries(rows));
    const id = unwrap(
      await api.instanceBackupCreate(
        "inst-fabric",
        "assembly",
        createTaskChannel((event) => useTaskStore.getState().applyEvent(event)),
      ),
    );
    try {
      show(<View id={id} />);
      fireEvent.click(await screen.findByRole("button", { name: "Pause" }));
      await waitFor(() => expect(useTaskStore.getState().tasks[id]?.status).toBe("paused"));
      const progress = useTaskStore.getState().tasks[id]?.done;
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 220));
      });
      expect(useTaskStore.getState().tasks[id]?.done).toBe(progress);
      fireEvent.click(screen.getByRole("button", { name: "Resume" }));
      await waitFor(() => expect(useTaskStore.getState().tasks[id]?.status).toBe("running"));
      fireEvent.click(screen.getByRole("button", { name: "Remove task" }));
      expect(useTaskStore.getState().tasks[id]).toBeTruthy();
      const confirm = screen.getByRole("dialog", { name: "Stop and remove this task?" });
      fireEvent.click(within(confirm).getByRole("button", { name: "Stop and remove" }));
      await waitFor(() => expect(useTaskStore.getState().tasks[id]).toBeUndefined());
      act(() =>
        useTaskStore
          .getState()
          .applyEvent({ type: "progress", id, done: 1, total: 2, stage: "stages.copy", speedBps: 1 }),
      );
      expect(useTaskStore.getState().tasks[id]).toBeUndefined();
      expect(unwrap(await api.tasksList()).some((row) => row.id === id)).toBe(false);
    } finally {
      const task = unwrap(await api.tasksList()).find((row) => row.id === id);
      if (task) await api.taskRemove(id);
      unsubscribe();
    }
  });
  it("does not offer pause, cancellation or removal during an irreversible phase", () => {
    const task: TaskView = {
      id: "install",
      kind: "appUpdate",
      titleKey: "tasks.appUpdate",
      status: "running",
      done: 1,
      total: 2,
      stage: "stages.install",
      speedBps: null,
      error: null,
      log: [],
      live: false,
      canPause: false,
      canCancel: false,
    };
    show(<TaskProgress task={task} />);
    expect(screen.queryByRole("button", { name: "Pause" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
    expect(screen.getByRole("button", { name: "Remove task" }).hasAttribute("disabled")).toBe(true);
  });
  it("offers resume while a bounded stage is still preparing to pause", () => {
    const task: TaskView = {
      id: "batch",
      kind: "contentInstall",
      titleKey: "tasks.contentInstall",
      status: "pausing",
      done: 1,
      total: 4,
      stage: "stages.download",
      speedBps: null,
      error: null,
      log: [],
      live: false,
      canPause: true,
      canCancel: true,
    };
    show(<TaskProgress task={task} />);
    expect(screen.getByRole("button", { name: "Resume" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Pause" })).toBeNull();
  });
});
