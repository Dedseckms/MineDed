import { useState } from "react";
import { useMutation } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { api, unwrap } from "../../api/client";
import { useStartTask } from "../../api/queries";
import { Button } from "../../components/ui/Button";
import { Section } from "../../components/ui/Card";
import { ConfirmDialog } from "../../components/ui/Modal";
import { ErrorMessage } from "../../components/ui/feedback";
import { isTaskActive } from "../../lib/tasks";
import { useTaskView } from "../../stores/taskStore";
import { TaskProgress } from "../tasks/TaskProgress";

export function StorageSection() {
  const { t, i18n } = useTranslation();
  const [selected, setSelected] = useState<string[]>([]);
  const [confirm, setConfirm] = useState(false);
  const [consumed, setConsumed] = useState(false);
  const scan = useMutation({
    mutationFn: async () => unwrap(await api.systemStorageScan()),
    onSuccess: () => {
      setSelected([]);
      setConsumed(false);
    },
  });
  const clean = useStartTask<{ scanId: string; categories: string[] }>({
    run: (vars, channel) => api.systemStorageClean(vars.scanId, vars.categories, channel),
    onFinished: () => setConsumed(true),
  });
  const task = useTaskView(clean.data);
  const busy = scan.isPending || clean.isPending || isTaskActive(task);
  const candidates =
    scan.data?.categories.filter(
      (category) => category.cleanable && ["cache", "logs"].includes(category.id) && selected.includes(category.id),
    ) ?? [];
  const bytes = candidates.reduce((total, category) => total + category.bytes, 0);
  const name = (id: string) =>
    i18n.exists(`storage.categories.${id}`) ? t(`storage.categories.${id}`) : t("storage.other");
  const formatBytes = (value: number) => t("storage.megabytes", { value: (value / 1024 / 1024).toFixed(1) });
  return (
    <Section title={t("storage.title")}>
      <p className="text-sm text-muted">{t("storage.hint")}</p>
      <Button size="sm" className="mt-3" disabled={busy} loading={scan.isPending} onClick={() => scan.mutate()}>
        {t("storage.scan")}
      </Button>
      <ErrorMessage error={scan.error} className="mt-3" />
      {scan.data ? (
        <div className="mt-4 space-y-3">
          <ul className="space-y-2">
            {scan.data.categories.map((category) => (
              <li
                key={category.id}
                className="flex items-center justify-between gap-3 rounded-lg bg-surface-2 p-3 text-sm"
              >
                <label className="flex items-center gap-3">
                  <input
                    type="checkbox"
                    disabled={!category.cleanable || !["cache", "logs"].includes(category.id) || busy || consumed}
                    checked={selected.includes(category.id)}
                    onChange={(event) =>
                      setSelected((current) =>
                        event.target.checked ? [...current, category.id] : current.filter((id) => id !== category.id),
                      )
                    }
                  />
                  <span>
                    {name(category.id)}
                    {!category.cleanable ? (
                      <span className="ml-2 text-xs text-muted">{t("storage.protected")}</span>
                    ) : null}
                  </span>
                </label>
                <span className="shrink-0 text-xs tabular-nums text-muted">
                  {formatBytes(category.bytes)} · {t("storage.files", { count: category.files })}
                </span>
              </li>
            ))}
          </ul>
          <p className="text-xs text-muted">{t("storage.worldsSafe")}</p>
          <Button size="sm" disabled={busy || consumed || candidates.length === 0} onClick={() => setConfirm(true)}>
            {t("storage.review", { size: formatBytes(bytes) })}
          </Button>
          {consumed ? (
            <p role="status" className="text-sm text-muted">
              {t("storage.rescan")}
            </p>
          ) : null}
        </div>
      ) : null}
      {task ? (
        <div className="mt-4">
          <TaskProgress task={task} compact />
        </div>
      ) : null}
      <ErrorMessage error={clean.error} className="mt-3" />
      <ConfirmDialog
        open={confirm}
        danger
        title={t("storage.confirmTitle")}
        message={t("storage.confirmHint", {
          names: candidates.map((category) => name(category.id)).join(", "),
          size: formatBytes(bytes),
        })}
        confirmLabel={t("storage.clean")}
        onCancel={() => setConfirm(false)}
        onConfirm={() => {
          setConfirm(false);
          if (scan.data && candidates.length)
            clean.mutate({ scanId: scan.data.scanId, categories: candidates.map((category) => category.id) });
        }}
      />
    </Section>
  );
}
