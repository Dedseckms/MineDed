import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import type { BackupInfo, BackupScope, Instance } from "../../bindings";
import { api, unwrap } from "../../api/client";
import { qk, useStartTask } from "../../api/queries";
import { Button } from "../../components/ui/Button";
import { ConfirmDialog, Modal } from "../../components/ui/Modal";
import { Tabs } from "../../components/ui/Tabs";
import { Badge, ErrorMessage } from "../../components/ui/feedback";
import { isTaskActive } from "../../lib/tasks";
import { useTaskView } from "../../stores/taskStore";
import { TaskProgress } from "../tasks/TaskProgress";

export function BackupsDialog({ instance, onClose }: { instance: Instance | null; onClose: () => void }) {
  return instance ? <BackupContents key={instance.id} instance={instance} onClose={onClose} /> : null;
}

function BackupContents({ instance, onClose }: { instance: Instance; onClose: () => void }) {
  const { t, i18n } = useTranslation();
  const qc = useQueryClient();
  const [scope, setScope] = useState<BackupScope>("assembly");
  const [restoring, setRestoring] = useState<BackupInfo | null>(null);
  const [creating, setCreating] = useState(false);
  const key = ["instance-backups", instance.id];
  const list = useQuery({ queryKey: key, queryFn: async () => unwrap(await api.instanceBackups(instance.id)) });
  const create = useStartTask<BackupScope>({
    run: (selected, channel) => api.instanceBackupCreate(instance.id, selected, channel),
    invalidate: [key],
  });
  const restore = useStartTask<string>({
    run: (backupId, channel) => api.instanceBackupRestore(instance.id, backupId, channel),
    onFinished: () => {
      void qc.invalidateQueries({ queryKey: qk.instances });
      void qc.invalidateQueries({ queryKey: key });
    },
  });
  const createTask = useTaskView(create.data);
  const restoreTask = useTaskView(restore.data);
  const busy = create.isPending || restore.isPending || isTaskActive(createTask) || isTaskActive(restoreTask);
  return (
    <Modal
      open
      onClose={onClose}
      wide
      title={t("backups.title", { name: instance.name })}
      footer={<Button onClick={onClose}>{t("common.close")}</Button>}
    >
      <p className="mb-4 text-sm text-muted">{t("backups.hint")}</p>
    <p className="mb-4 text-xs text-muted">{t("backups.capacityHint")}</p>
      <Tabs<BackupScope>
        value={scope}
        onChange={setScope}
        ariaLabel={t("backups.scopeLabel")}
        idPrefix="backup-scope"
        tabs={[
          { value: "assembly", label: t("backups.assembly") },
          { value: "worlds", label: t("backups.worlds") },
        ]}
      />
      <div role="tabpanel" aria-labelledby={`backup-scope-${scope}`} className="space-y-4 pt-4">
        <p className="text-xs text-muted">{t(`backups.${scope}Hint`)}</p>
        <Button size="sm" disabled={busy} onClick={() => setCreating(true)}>
          {t("backups.create")}
        </Button>
        {list.isPending ? <p className="text-sm text-muted">{t("common.loading")}</p> : null}
        <ErrorMessage error={list.error} onRetry={() => void list.refetch()} />
        {list.data?.filter((item) => item.scope === scope).length === 0 ? (
          <p className="text-sm text-muted">{t("backups.empty")}</p>
        ) : null}
        <ul className="space-y-2">
          {list.data
            ?.filter((item) => item.scope === scope)
            .map((backup) => (
              <li key={backup.id} className="flex items-center justify-between gap-3 rounded-lg bg-surface-2 p-3">
                <div className="min-w-0">
                  <p className="text-sm">{new Date(backup.createdAt).toLocaleString(i18n.language)}</p>
                  <p className="mt-1 text-xs text-muted">
                    {t("backups.size", { files: backup.files, mb: (backup.bytes / 1024 / 1024).toFixed(1) })}
                  </p>
                </div>
                <Button size="sm" disabled={busy} onClick={() => setRestoring(backup)}>
                  {t("backups.restore")}
                </Button>
              </li>
            ))}
        </ul>
        {createTask ? <TaskProgress task={createTask} compact /> : null}
        {restoreTask ? <TaskProgress task={restoreTask} compact /> : null}
        {restoreTask?.status === "succeeded" ? <Badge tone="accent">{t("backups.restored")}</Badge> : null}
        <ErrorMessage error={create.error} />
        <ErrorMessage error={restore.error} />
      </div>
      <ConfirmDialog
        open={creating}
        title={t("backups.createTitle")}
        message={t("backups.createHint")}
        confirmLabel={t("backups.create")}
        onCancel={() => setCreating(false)}
        onConfirm={() => {
          setCreating(false);
          create.mutate(scope);
        }}
      />
      <ConfirmDialog
        open={restoring !== null}
        danger
        title={t("backups.restoreTitle")}
        message={t("backups.restoreHint", { scope: t(`backups.${restoring?.scope ?? scope}`) })}
        confirmLabel={t("backups.restore")}
        onCancel={() => setRestoring(null)}
        onConfirm={() => {
          if (restoring) restore.mutate(restoring.id);
          setRestoring(null);
        }}
      />
    </Modal>
  );
}
