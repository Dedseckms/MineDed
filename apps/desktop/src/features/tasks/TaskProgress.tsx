import { useTranslation } from "react-i18next";
import { useState } from "react";

import { Button } from "../../components/ui/Button";
import { ProgressBar } from "../../components/ui/ProgressBar";
import { Badge, ErrorMessage } from "../../components/ui/feedback";
import { useCancelTask, usePauseTask, useResumeTask, useRemoveTask } from "../../api/queries";
import { ConfirmDialog } from "../../components/ui/Modal";
import { type TaskView, formatSpeed, isTaskActive, stageKey, taskFraction } from "../../lib/tasks";

/** Translates a backend-provided i18n key, with a generic fallback. */
export function useKeyLabel() {
  const { t, i18n } = useTranslation();
  return (key: string, fallback: string) => (key && i18n.exists(key) ? t(key) : t(fallback));
}

const STATUS_TONE = {
  running: "info",
  pausing: "warning",
  paused: "warning",
  cancelling: "warning",
  succeeded: "accent",
  failed: "danger",
  cancelled: "neutral",
} as const;

export function TaskProgress({ task, compact = false }: { task: TaskView; compact?: boolean }) {
  const { t, i18n } = useTranslation();
  const label = useKeyLabel();
  const cancel = useCancelTask();
  const pause = usePauseTask();
  const resume = useResumeTask();
  const remove = useRemoveTask();
  const [confirmRemove, setConfirmRemove] = useState(false);
  const active = isTaskActive(task);
  const controlling = pause.isPending || resume.isPending || cancel.isPending || remove.isPending;
  const fraction = taskFraction(task);
  const speed = task.speedBps !== null && task.status === "running" ? formatSpeed(task.speedBps) : null;

  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="min-w-0 flex-1">
          {!compact ? <p className="truncate text-sm font-medium">{label(task.titleKey, "tasks.generic")}</p> : null}
          <p className="truncate text-xs text-muted">
            {task.status === "running"
              ? label(stageKey(task.stage, i18n.exists.bind(i18n)), "stages.working")
              : t(`taskStatus.${task.status}`)}
          </p>
        </div>
        <div className="flex max-w-full flex-wrap items-center justify-end gap-2 text-xs text-muted tabular-nums">
          {speed ? <span>{t("tasks.speed", { value: speed.value, unit: t(speed.unitKey) })}</span> : null}
          {fraction !== null && active ? <span>{Math.round(fraction * 100)}%</span> : null}
          {task.status !== "running" ? (
            <Badge tone={STATUS_TONE[task.status]}>{t(`taskStatus.${task.status}`)}</Badge>
          ) : null}
          {active &&
          task.canPause !== false &&
          (task.status === "running" || task.status === "paused" || task.status === "pausing") ? (
            <Button
              size="sm"
              variant="ghost"
              disabled={controlling}
              onClick={() =>
                task.status === "paused" || task.status === "pausing" ? resume.mutate(task.id) : pause.mutate(task.id)
              }
            >
              {t(task.status === "paused" || task.status === "pausing" ? "tasks.resume" : "tasks.pause")}
            </Button>
          ) : null}
          {active && task.canCancel !== false ? (
            <Button
              size="sm"
              variant="ghost"
              loading={cancel.isPending}
              disabled={controlling || task.status === "cancelling"}
              onClick={() => cancel.mutate(task.id)}
              aria-label={t("tasks.cancel")}
            >
              {t("tasks.cancel")}
            </Button>
          ) : null}
          {!compact ? (
            <Button
              size="sm"
              variant="ghost"
              loading={remove.isPending}
              disabled={controlling || (active && task.canCancel === false)}
              onClick={() => (active ? setConfirmRemove(true) : remove.mutate(task.id))}
              aria-label={t("tasks.remove")}
            >
              {t("tasks.remove")}
            </Button>
          ) : null}
        </div>
      </div>
      {active ? <ProgressBar value={fraction} label={label(task.titleKey, "tasks.generic")} /> : null}
      {task.status === "failed" && task.error ? <ErrorMessage error={task.error} /> : null}
      {cancel.error ? <ErrorMessage error={cancel.error} /> : null}
      {pause.error ? <ErrorMessage error={pause.error} /> : null}
      {resume.error ? <ErrorMessage error={resume.error} /> : null}
      {remove.error ? <ErrorMessage error={remove.error} /> : null}
      <ConfirmDialog
        open={confirmRemove}
        title={t("tasks.removeActiveTitle")}
        message={t("tasks.removeActiveHint")}
        confirmLabel={t("tasks.stopAndRemove")}
        onCancel={() => setConfirmRemove(false)}
        onConfirm={() => {
          setConfirmRemove(false);
          remove.mutate(task.id);
        }}
      />
    </div>
  );
}
