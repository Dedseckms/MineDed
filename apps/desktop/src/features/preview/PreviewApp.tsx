import { useEffect, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "../../components/ui/Button";
import { Badge } from "../../components/ui/feedback";
import { Icon, type IconName } from "../../components/ui/Icon";
import { Tabs } from "../../components/ui/Tabs";
import { ConfirmDialog, Modal } from "../../components/ui/Modal";

type Tab = "library" | "tasks" | "diagnostics" | "rooms" | "storage";
type TaskState = "running" | "paused" | "queued" | "succeeded" | "cancelled" | "cancelling";
type DemoTask = {
  id: string;
  title: string;
  progress: number;
  status: TaskState;
  remove: boolean;
};
type Confirmation = {
  title: string;
  message: string;
  label: string;
  run: () => void;
};
const NAV: { id: Tab; icon: IconName }[] = [
  { id: "library", icon: "layers" },
  { id: "tasks", icon: "tasks" },
  { id: "diagnostics", icon: "shield" },
  { id: "rooms", icon: "users" },
  { id: "storage", icon: "folder" },
];
const initialTasks = (): DemoTask[] => [
  {
    id: "pack",
    title: "packTask",
    progress: 48,
    status: "running",
    remove: false,
  },
  {
    id: "repair",
    title: "repairTask",
    progress: 0,
    status: "queued",
    remove: false,
  },
  {
    id: "java",
    title: "javaTask",
    progress: 100,
    status: "succeeded",
    remove: false,
  },
];

function Panel({
  title,
  hint,
  children,
  action,
}: {
  title: string;
  hint?: string;
  children: ReactNode;
  action?: ReactNode;
}) {
  return (
    <section className="rounded-2xl border border-border bg-surface p-5 sm:p-6">
      <div className="mb-5 flex flex-wrap items-start justify-between gap-3">
        <div>
          <h2 className="font-semibold">{title}</h2>
          {hint ? <p className="mt-1 max-w-2xl text-sm text-muted">{hint}</p> : null}
        </div>
        {action}
      </div>
      {children}
    </section>
  );
}

/** Local, deliberately simulated first look. This component never calls the backend. */
export function PreviewApp() {
  const { t } = useTranslation();
  const p = (key: string, values?: Record<string, string | number>) => t(`preview170.${key}`, values);
  const [tab, setTab] = useState<Tab>("library");
  const [tasks, setTasks] = useState(initialTasks);
  const [confirmation, setConfirmation] = useState<Confirmation | null>(null);
  const [folder, setFolder] = useState(false);
  const [notice, setNotice] = useState("");
  const [snapshots, setSnapshots] = useState(["initialSnapshot"]);
  const [worldBackup, setWorldBackup] = useState(false);
  const [updated, setUpdated] = useState(false);
  const [pinned, setPinned] = useState(false);
  const [networkChecked, setNetworkChecked] = useState(false);
  const [crash, setCrash] = useState("java");
  const [reconnecting, setReconnecting] = useState(false);
  const [compatibleCopy, setCompatibleCopy] = useState(false);
  const [scanned, setScanned] = useState(false);
  const [cleaned, setCleaned] = useState(false);
  const [cleanupSelected, setCleanupSelected] = useState(true);

  // Timers simulate lifecycle boundaries only; no task futures or files are touched.
  useEffect(() => {
    const timer = window.setInterval(
      () =>
        setTasks((list) =>
          list.map((task) =>
            task.status === "running" ? { ...task, progress: Math.min(98, task.progress + 1) } : task,
          ),
        ),
      1800,
    );
    return () => window.clearInterval(timer);
  }, []);
  useEffect(() => {
    if (!tasks.some((task) => task.status === "cancelling")) return;
    const timer = window.setTimeout(
      () =>
        setTasks((list) =>
          list.flatMap((task) =>
            task.status !== "cancelling" ? [task] : task.remove ? [] : [{ ...task, status: "cancelled" as const }],
          ),
        ),
      650,
    );
    return () => window.clearTimeout(timer);
  }, [tasks]);
  useEffect(() => {
    if (!reconnecting) return;
    const timer = window.setTimeout(() => setReconnecting(false), 1200);
    return () => window.clearTimeout(timer);
  }, [reconnecting]);

  function reset() {
    setTasks(initialTasks());
    setSnapshots(["initialSnapshot"]);
    setWorldBackup(false);
    setUpdated(false);
    setPinned(false);
    setNetworkChecked(false);
    setReconnecting(false);
    setCompatibleCopy(false);
    setCrash("java");
    setScanned(false);
    setCleaned(false);
    setCleanupSelected(true);
    setNotice("");
    setConfirmation(null);
    setFolder(false);
  }
  function confirm(title: string, message: string, label: string, run: () => void) {
    setConfirmation({ title, message, label, run });
  }
  function exportReport() {
    const blob = new Blob(
      [
        JSON.stringify(
          {
            demonstration: true,
            version: "1.7.0-preview",
            diagnosis: crash,
            credentials: "[REDACTED]",
            userPath: "[REDACTED]",
            server: "[REDACTED]",
          },
          null,
          2,
        ),
      ],
      { type: "application/json" },
    );
    const url = URL.createObjectURL(blob);
    const link = document.createElement("a");
    link.href = url;
    link.download = "MineDed-demo-diagnostics.json";
    link.click();
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
    setNotice("reportNotice");
  }

  return (
    <div className="text-text">
      <div className="mb-5 flex flex-wrap items-center justify-between gap-3">
        <Badge tone="warning">{p("demoData")}</Badge>
        <Button size="sm" variant="ghost" onClick={reset}>
          {p("reset")}
        </Button>
      </div>
      <Tabs<Tab>
        value={tab}
        onChange={(value) => {
          setTab(value);
          setNotice("");
        }}
        tabs={NAV.map((item) => ({
          value: item.id,
          label: p(`tabs.${item.id}`),
        }))}
        ariaLabel={p("navigation")}
        idPrefix="preview170"
      />
      <div role="tabpanel" id={`preview170-panel-${tab}`} aria-labelledby={`preview170-${tab}`} className="pt-6">
        <header className="mb-7 flex flex-wrap items-start justify-between gap-4">
          <div>
            <p className="mb-2 text-xs font-medium uppercase tracking-[.18em] text-accent">{p("firstLook")}</p>
            <h2 className="text-2xl font-semibold tracking-tight sm:text-3xl">{p(`tabs.${tab}`)}</h2>
            <p className="mt-2 max-w-2xl text-sm text-muted">{p(`intro.${tab}`)}</p>
          </div>
          <Badge tone="warning">{p("demoData")}</Badge>
        </header>
        {notice ? (
          <div role="status" className="mb-5 rounded-xl border border-accent/25 bg-accent/5 px-4 py-3 text-sm">
            {p(notice)}
          </div>
        ) : null}
        <div className="space-y-5">
          {tab === "library" ? (
            <>
              <Panel
                title={p("sampleInstance")}
                hint={p("instanceHint")}
                action={<Badge tone="accent">{p("stable")}</Badge>}
              >
                <div className="mb-5 flex flex-wrap gap-2">
                  <Badge>1.21.10</Badge>
                  <Badge>{p("modNames.fabric")}</Badge>
                  <Badge>{p("modsCount", { count: 42 })}</Badge>
                  <Badge>{p("lastLaunch")}</Badge>
                </div>
                <div className="flex flex-wrap gap-2">
                  <Button icon={<Icon name="folder" />} onClick={() => setFolder(true)}>
                    {p("openFolder")}
                  </Button>
                  <Button
                    icon={<Icon name="copy" />}
                    onClick={() =>
                      confirm(p("snapshotTitle"), p("snapshotConfirm"), p("simulate"), () => {
                        setSnapshots((list) => [...list, "manualSnapshot"]);
                        setNotice("snapshotNotice");
                      })
                    }
                  >
                    {p("createSnapshot")}
                  </Button>
                </div>
              </Panel>
              <div className="grid gap-5 xl:grid-cols-2">
                <Panel title={p("restorePoints")} hint={p("restoreHint")}>
                  <ul className="space-y-3">
                    {snapshots.map((name, index) => (
                      <li
                        key={`${name}-${index}`}
                        className="flex items-center justify-between gap-3 rounded-xl bg-surface-2 p-3"
                      >
                        <div>
                          <p className="text-sm font-medium">{p(name)}</p>
                          <p className="mt-1 text-xs text-muted">{p("snapshotSize")}</p>
                        </div>
                        <Button
                          size="sm"
                          onClick={() =>
                            confirm(p("restoreTitle"), p("restoreConfirm"), p("simulate"), () => {
                              setUpdated(false);
                              setNotice("restoreNotice");
                            })
                          }
                        >
                          {p("restore")}
                        </Button>
                      </li>
                    ))}
                  </ul>
                </Panel>
                <Panel title={p("worldBackups")} hint={p("worldsHint")}>
                  <div className="mb-4 flex items-center gap-3 rounded-xl bg-surface-2 p-4">
                    <Icon name="shield" className="size-7 text-accent" />
                    <div>
                      <p className="text-sm font-medium">{p(worldBackup ? "worldBackupReady" : "worldBackupNone")}</p>
                      <p className="mt-1 text-xs text-muted">{p("retention")}</p>
                    </div>
                  </div>
                  <Button
                    size="sm"
                    onClick={() => {
                      setWorldBackup(true);
                      setNotice("worldBackupNotice");
                    }}
                  >
                    {p("backupWorld")}
                  </Button>
                </Panel>
              </div>
              <Panel
                title={p("updatePlan")}
                hint={p("updateHint")}
                action={<Badge tone={updated ? "accent" : "info"}>{p(updated ? "demoApplied" : "twoChanges")}</Badge>}
              >
                <div className="overflow-x-auto">
                  <table className="w-full text-left text-sm">
                    <thead className="text-xs text-muted">
                      <tr>
                        <th className="pb-3 font-medium">{p("mod")}</th>
                        <th className="pb-3 font-medium">{p("before")}</th>
                        <th className="pb-3 font-medium">{p("after")}</th>
                        <th className="pb-3 font-medium">{p("control")}</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-border">
                      <tr>
                        <td className="py-4 font-medium">{p("modNames.sodium")}</td>
                        <td>{updated && !pinned ? "0.6.14" : "0.6.13"}</td>
                        <td className="text-accent">0.6.14</td>
                        <td>
                          <label className="flex items-center gap-2">
                            <input
                              type="checkbox"
                              disabled={updated}
                              checked={pinned}
                              onChange={(e) => setPinned(e.target.checked)}
                            />
                            {p("pinVersion")}
                          </label>
                        </td>
                      </tr>
                      <tr>
                        <td className="py-4 font-medium">{p("modNames.fabricApi")}</td>
                        <td>{updated ? "0.129.0" : "0.128.0"}</td>
                        <td className="text-accent">0.129.0</td>
                        <td>
                          <Badge>{p("dependencyCheck")}</Badge>
                        </td>
                      </tr>
                    </tbody>
                  </table>
                </div>
                <Button
                  size="sm"
                  disabled={updated}
                  onClick={() =>
                    confirm(p("updatePlan"), p("updateConfirm"), p("simulate"), () => {
                      setSnapshots((list) => [...list, "beforeUpdate"]);
                      setUpdated(true);
                      setNotice(pinned ? "pinnedUpdateNotice" : "updateNotice");
                    })
                  }
                >
                  {p("previewUpdate")}
                </Button>
              </Panel>
            </>
          ) : null}
          {tab === "tasks" ? (
            <Panel
              title={p("taskQueue")}
              hint={p("taskHint")}
              action={<Badge>{p("taskCount", { count: tasks.length })}</Badge>}
            >
              <ul className="space-y-4">
                {tasks.map((task) => (
                  <li key={task.id} className="rounded-xl border border-border p-4">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <h3 className="text-sm font-medium">{p(task.title)}</h3>
                      <Badge
                        tone={
                          task.status === "running" ? "accent" : task.status === "cancelling" ? "warning" : "neutral"
                        }
                      >
                        {p(`status.${task.status}`)}
                      </Badge>
                    </div>
                    <div
                      role="progressbar"
                      aria-label={p(task.title)}
                      aria-valuenow={task.progress}
                      aria-valuemin={0}
                      aria-valuemax={100}
                      className="my-3 h-1.5 overflow-hidden rounded-full bg-surface-2"
                    >
                      <div className="h-full rounded-full bg-accent" style={{ width: `${task.progress}%` }} />
                    </div>
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="mr-auto text-xs tabular-nums text-muted">
                        {task.progress}% · {p(task.status === "running" ? "speed" : "demoTask")}
                      </span>
                      {task.status === "running" || task.status === "paused" || task.status === "queued" ? (
                        <>
                          <Button
                            size="sm"
                            variant="ghost"
                            onClick={() =>
                              setTasks((list) =>
                                list.map((item) =>
                                  item.id === task.id
                                    ? {
                                        ...item,
                                        status: item.status === "running" ? "paused" : "running",
                                      }
                                    : item,
                                ),
                              )
                            }
                          >
                            {p(task.status === "running" ? "pause" : "resume")}
                          </Button>
                          <Button
                            size="sm"
                            variant="ghost"
                            onClick={() =>
                              setTasks((list) =>
                                list.map((item) => (item.id === task.id ? { ...item, status: "cancelling" } : item)),
                              )
                            }
                          >
                            {p("stop")}
                          </Button>
                        </>
                      ) : null}
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={task.status === "cancelling"}
                        onClick={() => {
                          const active = ["running", "paused", "queued"].includes(task.status);
                          if (active)
                            confirm(p("deleteTask"), p("deleteTaskConfirm"), p("stopAndRemove"), () =>
                              setTasks((list) =>
                                list.map((item) =>
                                  item.id === task.id
                                    ? {
                                        ...item,
                                        status: "cancelling",
                                        remove: true,
                                      }
                                    : item,
                                ),
                              ),
                            );
                          else setTasks((list) => list.filter((item) => item.id !== task.id));
                        }}
                      >
                        {p("remove")}
                      </Button>
                    </div>
                  </li>
                ))}
              </ul>
              {tasks.length === 0 ? <p className="py-8 text-center text-sm text-muted">{p("emptyQueue")}</p> : null}
            </Panel>
          ) : null}
          {tab === "diagnostics" ? (
            <>
              <Panel title={p("crashTitle")} hint={p("crashHint")}>
                <label className="mb-4 flex flex-wrap items-center gap-3 text-sm">
                  {p("scenario")}
                  <select
                    className="rounded-lg border border-border bg-surface-2 px-3 py-2"
                    value={crash}
                    onChange={(e) => setCrash(e.target.value)}
                  >
                    <option value="java">{p("javaScenario")}</option>
                    <option value="dependency">{p("dependencyScenario")}</option>
                  </select>
                </label>
                <div className="rounded-xl border border-warning/30 bg-warning/5 p-4">
                  <p className="font-medium text-warning">{p(crash === "java" ? "javaCause" : "dependencyCause")}</p>
                  <p className="mt-2 text-sm text-muted">{p(crash === "java" ? "javaAction" : "dependencyAction")}</p>
                  <Button size="sm" className="mt-4" onClick={() => setNotice("repairNotice")}>
                    {p(crash === "java" ? "selectJava" : "showDependency")}
                  </Button>
                </div>
                <div className="mt-4 flex flex-wrap items-center gap-3">
                  <Button size="sm" icon={<Icon name="download" />} onClick={exportReport}>
                    {p("exportReport")}
                  </Button>
                  <span className="text-xs text-muted">{p("reportPrivacy")}</span>
                </div>
              </Panel>
              <Panel
                title={p("connectionTitle")}
                hint={p("connectionHint")}
                action={
                  <Button size="sm" onClick={() => setNetworkChecked(true)}>
                    {p("runChecks")}
                  </Button>
                }
              >
                <div className="grid gap-3 sm:grid-cols-2">
                  {["node", "dns", "core", "selectedApp"].map((check) => (
                    <div key={check} className="flex items-center justify-between gap-3 rounded-xl bg-surface-2 p-4">
                      <span className="text-sm">{p(`checks.${check}`)}</span>
                      <Badge
                        tone={
                          networkChecked
                            ? check === "dns" || check === "selectedApp"
                              ? "warning"
                              : "accent"
                            : "neutral"
                        }
                      >
                        {p(
                          networkChecked
                            ? check === "dns" || check === "selectedApp"
                              ? "needsAttention"
                              : "ok"
                            : "notChecked",
                        )}
                      </Badge>
                    </div>
                  ))}
                </div>
                {networkChecked ? (
                  <p role="status" className="mt-4 rounded-lg border border-warning/25 p-3 text-sm text-warning">
                    {p("hotspotNotice")}
                  </p>
                ) : null}
              </Panel>
            </>
          ) : null}
          {tab === "rooms" ? (
            <>
              <Panel
                title={p("roomTitle")}
                hint={p("roomHint")}
                action={<Badge tone="accent">{p("roomAvailable")}</Badge>}
              >
                <div className="space-y-3">
                  {[
                    { name: "Alex", relay: false, delay: 34 },
                    { name: "River", relay: true, delay: 78 },
                  ].map((peer) => (
                    <div key={peer.name} className="flex flex-wrap items-center gap-3 rounded-xl bg-surface-2 p-4">
                      <div className="flex size-9 items-center justify-center rounded-lg bg-accent/10 font-medium text-accent">
                        {peer.name[0]}
                      </div>
                      <span className="flex-1 text-sm font-medium">{peer.name}</span>
                      <Badge tone={peer.relay ? "info" : "accent"}>{p(peer.relay ? "relay" : "direct")}</Badge>
                      <span className="text-xs tabular-nums text-muted">
                        {peer.delay} {p("ms")}
                      </span>
                      {peer.relay ? (
                        <Button size="sm" variant="ghost" loading={reconnecting} onClick={() => setReconnecting(true)}>
                          {p(reconnecting ? "reconnecting" : "testReconnect")}
                        </Button>
                      ) : null}
                    </div>
                  ))}
                </div>
                <p className="mt-4 text-xs text-muted">{p("roomIsolation")}</p>
              </Panel>
              <Panel title={p("hostPackTitle")} hint={p("hostPackHint")}>
                <ul className="mb-4 space-y-3 text-sm">
                  <li className="flex justify-between gap-3">
                    <span>{p("modNames.fabricApi")}</span>
                    <Badge tone="info">{p("updateOne")}</Badge>
                  </li>
                  <li className="flex justify-between gap-3">
                    <span>{p("modNames.voiceChat")}</span>
                    <Badge tone="accent">{p("addOne")}</Badge>
                  </li>
                  <li className="flex justify-between gap-3">
                    <span>{p("modNames.optifine")}</span>
                    <Badge tone="warning">{p("incompatible")}</Badge>
                  </li>
                </ul>
                <Button
                  size="sm"
                  disabled={compatibleCopy}
                  onClick={() =>
                    confirm(p("compatibleCopy"), p("copyConfirm"), p("simulate"), () => {
                      setCompatibleCopy(true);
                      setNotice("copyNotice");
                    })
                  }
                >
                  {p(compatibleCopy ? "copyCreated" : "compatibleCopy")}
                </Button>
              </Panel>
            </>
          ) : null}
          {tab === "storage" ? (
            <>
              <Panel
                title={p("storageTitle")}
                hint={p("storageHint")}
                action={
                  <Button size="sm" onClick={() => setScanned(true)}>
                    {p("scan")}
                  </Button>
                }
              >
                <div className="grid gap-3 sm:grid-cols-3">
                  {[
                    { key: "instancesSize", value: "12.4" },
                    { key: "sharedSize", value: "3.8" },
                    { key: "cacheSize", value: cleaned ? "0.0" : "1.6" },
                  ].map((item) => (
                    <div key={item.key} className="rounded-xl bg-surface-2 p-4">
                      <p className="text-xs text-muted">{p(item.key)}</p>
                      <p className="mt-2 text-2xl font-semibold tabular-nums">
                        {item.value} <span className="text-sm font-normal text-muted">{p("gb")}</span>
                      </p>
                    </div>
                  ))}
                </div>
                {scanned ? (
                  <div className="mt-5 space-y-4">
                    <label className="flex items-start gap-3 rounded-xl border border-border p-4 text-sm">
                      <input
                        className="mt-1"
                        type="checkbox"
                        checked={cleanupSelected}
                        disabled={cleaned}
                        onChange={(e) => setCleanupSelected(e.target.checked)}
                      />
                      <span>
                        <span className="block font-medium">{p("cleanupCandidate")}</span>
                        <span className="mt-1 block text-xs text-muted">{p("cleanupDetails")}</span>
                      </span>
                    </label>
                    <p className="flex items-center gap-2 text-sm text-accent">
                      <Icon name="shield" />
                      {p("worldsProtected")}
                    </p>
                    <Button
                      size="sm"
                      disabled={!cleanupSelected || cleaned}
                      onClick={() =>
                        confirm(p("cleanupPreview"), p("cleanupConfirm"), p("simulateCleanup"), () => {
                          setCleaned(true);
                          setNotice("cleanupNotice");
                        })
                      }
                    >
                      {p(cleaned ? "demoCleaned" : "cleanupPreview")}
                    </Button>
                  </div>
                ) : (
                  <p className="mt-5 text-sm text-muted">{p("scanFirst")}</p>
                )}
              </Panel>
              <Panel title={p("buildCacheTitle")} hint={p("buildCacheHint")}>
                <p className="text-sm text-muted">{p("buildCacheDetails")}</p>
              </Panel>
            </>
          ) : null}
        </div>
      </div>
      <ConfirmDialog
        open={confirmation !== null}
        title={confirmation?.title}
        message={confirmation?.message}
        confirmLabel={confirmation?.label}
        onCancel={() => setConfirmation(null)}
        onConfirm={() => {
          confirmation?.run();
          setConfirmation(null);
        }}
      />
      <Modal
        open={folder}
        onClose={() => setFolder(false)}
        title={p("folderTitle")}
        footer={<Button onClick={() => setFolder(false)}>{t("common.close")}</Button>}
      >
        <p className="text-sm text-muted">{p("folderExplanation")}</p>
        <code className="mt-4 block break-all rounded-lg bg-surface-2 p-3 text-xs">{p("samplePath")}</code>
      </Modal>
    </div>
  );
}
