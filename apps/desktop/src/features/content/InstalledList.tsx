import { type ReactNode, useState } from "react";
import { useTranslation } from "react-i18next";

import type { ContentKind, InstalledContent, Instance, LocalDepIssue } from "../../bindings";
import { pickFiles } from "../../api/dialog";
import { useAddLocalContent, useCheckLocalDeps, useContentPins, useRemoveContent, useSetContentEnabled, useSetContentPinned } from "../../api/queries";
import type { InstallRequest } from "./InstallPlanDialog";
import { LocalDepsDialog } from "./LocalDepsDialog";
import { Button } from "../../components/ui/Button";
import { Icon } from "../../components/ui/Icon";
import { ConfirmDialog } from "../../components/ui/Modal";
import { VirtualList } from "../../components/ui/VirtualList";
import { TextInput } from "../../components/ui/form";
import { Badge, EmptyState, ErrorMessage } from "../../components/ui/feedback";
import { LOCAL_EXTS, displayName, filterInstalled, isLocalKind, sourceTone } from "../../lib/content";
import { ProjectPageLink } from "./ProjectPageLink";

const ROW_HEIGHT = 60;
const LIST_HEIGHT = 480;

function Row({
  item,
  onToggle,
  onRemove,
  pinned,
  pinBusy,
  onPin,
}: {
  item: InstalledContent;
  onToggle: (enabled: boolean) => void;
  onRemove: () => void;
  pinned: boolean;
  pinBusy: boolean;
  onPin: () => void;
}) {
  const { t } = useTranslation();
  const name = displayName(item);
  return (
    <div className={`flex h-full items-center gap-3 border-b border-border px-3 ${item.enabled ? "" : "opacity-60"}`}>
      <button
        type="button"
        role="switch"
        aria-checked={item.enabled}
        aria-label={t(item.enabled ? "content.disable" : "content.enable", { name })}
        onClick={() => onToggle(!item.enabled)}
        className={`relative h-5 w-9 shrink-0 cursor-pointer rounded-full transition-colors ${item.enabled ? "bg-accent" : "bg-border"}`}
      >
        <span className={`absolute top-0.5 left-0.5 size-4 rounded-full bg-white shadow transition-transform ${item.enabled ? "translate-x-4" : ""}`} />
      </button>
      <div className="min-w-0 flex-1">
        <p className="truncate text-sm font-medium">{name}</p>
        <p className="truncate text-xs text-muted">
          {item.versionNumber ? `${item.versionNumber} · ` : ""}
          {item.fileName}
        </p>
      </div>
      {item.broken ? <Badge tone="warning">{t("content.broken")}</Badge> : null}
      {pinned ? <Badge tone="warning">{t("content.pins.pinned")}</Badge> : item.updateAvailable ? <Badge tone="info">{t("content.updateAvailable")}</Badge> : null}
      <Badge tone={sourceTone(item.source)}>{t(`content.source.${item.source}`)}</Badge>
      <ProjectPageLink source={item.source} projectId={item.projectId} slug={item.slug} kind={item.kind} iconOnly />
      <Button size="sm" variant="ghost" disabled={pinBusy} aria-pressed={pinned} title={t(pinned ? "content.pins.unpinHint" : "content.pins.pinHint")} aria-label={t(pinned ? "content.pins.unpinNamed" : "content.pins.pinNamed", { name })} icon={<Icon name={pinned ? "lock" : "shield"} />} onClick={onPin} />
      <Button size="sm" variant="ghost" className="text-danger" icon={<Icon name="trash" />} aria-label={t("content.removeNamed", { name })} onClick={onRemove} />
    </div>
  );
}

/**
 * Dependency check of local mod jars: after "Add from computer" (only the new
 * files; the dialog opens only when something is wrong) and on demand (all mods).
 */
function useLocalDeps(instance: Instance) {
  const check = useCheckLocalDeps(instance.id);
  const [issues, setIssues] = useState<LocalDepIssue[] | null>(null);
  const run = (fileNames: string[], quiet: boolean) => {
    if (fileNames.length === 0 && quiet) return;
    check.mutate(fileNames, {
      onSuccess: (found) => {
        if (found.length > 0 || !quiet) setIssues(found);
      },
    });
  };
  return { check, issues, run, close: () => setIssues(null) };
}

/** "Add from computer": multi-file pick → `content_add_local`; errors shown under the list. */
function useAddLocal(instance: Instance, kind: ContentKind, onAdded: (files: string[]) => void) {
  const { t } = useTranslation();
  const add = useAddLocalContent(instance.id);
  const [pickError, setPickError] = useState<unknown>(null);
  const pick = async () => {
    if (!isLocalKind(kind)) return;
    setPickError(null);
    add.reset();
    try {
      const exts = [...LOCAL_EXTS[kind]];
      const paths = await pickFiles([{ name: t(`dialog.${exts[0] ?? "zip"}`), extensions: exts }]);
      if (paths.length > 0) add.mutate({ kind, paths }, { onSuccess: (added) => onAdded(added.map((c) => c.fileName)) });
    } catch (e) {
      setPickError(e);
    }
  };
  const button = isLocalKind(kind) ? (
    <Button size="sm" icon={<Icon name="upload" />} loading={add.isPending} onClick={() => void pick()}>
      {t("content.addLocal")}
    </Button>
  ) : null;
  return { button, error: add.error ?? pickError };
}

/** Installed files of one kind: toggle, remove, filter; windowed for big packs. */
export function InstalledList({
  instance,
  kind,
  items,
  onBrowse,
  onInstall,
  extra,
}: {
  instance: Instance;
  kind: ContentKind;
  items: InstalledContent[];
  /** Rendered above the list, e.g. pack files that still need a manual download. */
  extra?: ReactNode;
  onBrowse: () => void;
  /** Installs suggested dependencies through the regular plan dialog. */
  onInstall: (r: InstallRequest) => void;
}) {
  const { t } = useTranslation();
  const [filter, setFilter] = useState("");
  const [removing, setRemoving] = useState<InstalledContent | null>(null);
  const toggle = useSetContentEnabled(instance.id);
  const remove = useRemoveContent(instance.id);
  const pins = useContentPins(instance.id);
  const setPinned = useSetContentPinned(instance.id);
  const shown = filterInstalled(items, filter);
  const enabled = items.filter((c) => c.enabled).length;
  const mods = kind === "mod";
  const deps = useLocalDeps(instance);
  const addLocal = useAddLocal(instance, kind, (files) => {
    if (mods) deps.run(files, true);
  });
  const depsDialog = (
    <LocalDepsDialog
      issues={deps.issues}
      onClose={deps.close}
      onInstall={(r) => {
        deps.close();
        onInstall(r);
      }}
    />
  );

  if (items.length === 0) {
    return (
      <div className="flex flex-col gap-3">
        {extra}
        <EmptyState title={t(`content.emptyKind.${kind}`)}>
          <div className="flex flex-wrap justify-center gap-2">
            <Button variant="primary" icon={<Icon name="search" />} onClick={onBrowse}>
              {t("content.browse")}
            </Button>
            {addLocal.button}
          </div>
        </EmptyState>
        <ErrorMessage error={addLocal.error} />
        {depsDialog}
      </div>
    );
  }

  return (
    <div className="flex flex-col gap-3">
      {extra}
      <div className="flex flex-wrap items-center gap-2">
        <TextInput
          type="search"
          aria-label={t("content.filterInstalled")}
          placeholder={t("content.filterInstalled")}
          className="max-w-xs"
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
        />
        <span className="text-xs text-muted">{t("content.enabledCount", { enabled, total: items.length })}</span>
        <div className="ml-auto flex flex-wrap gap-2">
          {mods ? (
            <Button
              size="sm"
              icon={<Icon name="shield" />}
              loading={deps.check.isPending}
              onClick={() => deps.run(items.map((c) => c.fileName), false)}
            >
              {t("content.localDeps.check")}
            </Button>
          ) : null}
          {addLocal.button}
          <Button size="sm" icon={<Icon name="search" />} onClick={onBrowse}>
            {t("content.browse")}
          </Button>
        </div>
      </div>
      <ErrorMessage error={addLocal.error ?? deps.check.error} />
      {depsDialog}
      <div className="rounded-xl border border-border bg-surface">
        {shown.length === 0 ? (
          <p className="p-4 text-sm text-muted">{t("content.noMatches")}</p>
        ) : (
          <VirtualList
            items={shown}
            rowHeight={ROW_HEIGHT}
            height={LIST_HEIGHT}
            ariaLabel={t(`content.kind.${kind}`)}
            getKey={(c) => c.fileName}
            renderRow={(c) => (
              <Row
                item={c}
                pinned={pins.data?.includes(c.fileName) ?? false}
                pinBusy={pins.isPending || pins.isError || setPinned.isPending}
                onPin={() => setPinned.mutate({ fileName: c.fileName, pinned: !pins.data?.includes(c.fileName) })}
                onToggle={(v) => toggle.mutate({ fileName: c.fileName, enabled: v })}
                onRemove={() => {
                  remove.reset();
                  setRemoving(c);
                }}
              />
            )}
          />
        )}
      </div>
      <ErrorMessage error={toggle.error} />
      <ErrorMessage error={pins.error ?? setPinned.error} />
      {pins.data?.length ? <p className="text-xs text-muted">{t("content.pins.hint")}</p> : null}
      <ConfirmDialog
        open={removing !== null}
        danger
        title={t("content.removeTitle")}
        message={t("content.removeMessage", { name: removing ? displayName(removing) : "" })}
        confirmLabel={t("common.delete")}
        loading={remove.isPending}
        error={remove.error ? <ErrorMessage error={remove.error} /> : null}
        onCancel={() => setRemoving(null)}
        onConfirm={() => {
          if (removing) remove.mutate(removing.fileName, { onSuccess: () => setRemoving(null) });
        }}
      />
    </div>
  );
}
