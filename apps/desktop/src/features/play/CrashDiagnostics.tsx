import { useState } from "react";
import { useMutation } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { api, unwrap } from "../../api/client";
import { Button } from "../../components/ui/Button";
import { Section } from "../../components/ui/Card";
import { ErrorMessage } from "../../components/ui/feedback";

export function CrashDiagnostics({ id }: { id: string }) {
  const { t, i18n } = useTranslation();
  const [copied, setCopied] = useState(false);
  const diagnose = useMutation({ mutationFn: async () => unwrap(await api.instanceDiagnose(id)) });
  const report = useMutation({ mutationFn: async () => unwrap(await api.instanceDiagnosticsExport(id)) });
  const copy = useMutation({
    mutationFn: async () => {
      if (!report.data || !navigator.clipboard) throw new Error(t("diagnostics.copyUnavailable"));
      await navigator.clipboard.writeText(report.data);
    },
    onSuccess: () => setCopied(true),
  });
  const label = (key: string, fallback: string) => (i18n.exists(key) ? t(key) : t(fallback));
  return (
    <Section title={t("diagnostics.title")}>
      <p className="text-sm text-muted">{t("diagnostics.hint")}</p>
      <div className="mt-3 flex flex-wrap gap-2">
        <Button size="sm" loading={diagnose.isPending} onClick={() => diagnose.mutate()}>
          {t("diagnostics.run")}
        </Button>
        <Button
          size="sm"
          loading={report.isPending}
          onClick={() => {
            setCopied(false);
            report.mutate();
          }}
        >
          {t("diagnostics.export")}
        </Button>
      </div>
      <ErrorMessage error={diagnose.error} className="mt-3" />
      <ErrorMessage error={report.error} className="mt-3" />
      {diagnose.data?.length === 0 ? (
        <p role="status" className="mt-3 text-sm text-muted">
          {t("diagnostics.noFindings")}
        </p>
      ) : null}
      <ul className="mt-3 space-y-3">
        {diagnose.data?.map((finding) => (
          <li key={finding.code} className="rounded-lg border border-border p-3">
            <h3 className="text-sm font-medium">{label(finding.titleKey, "diagnostics.finding")}</h3>
            <p className="mt-1 text-sm text-muted">{label(finding.descriptionKey, "diagnostics.findingHint")}</p>
            {finding.actionKey ? (
              <p className="mt-2 text-sm text-accent">{label(finding.actionKey, "diagnostics.actionHint")}</p>
            ) : null}
          </li>
        ))}
      </ul>
      {report.data !== undefined ? (
        <div className="mt-3 space-y-2">
          <p className="text-xs text-muted">{t("diagnostics.redacted")}</p>
          <textarea
            aria-label={t("diagnostics.report")}
            readOnly
            value={report.data}
            rows={8}
            className="selectable w-full rounded-lg border border-border bg-surface-2 p-3 font-mono text-xs"
          />
          <Button size="sm" onClick={() => copy.mutate()}>
            {t(copied ? "common.copied" : "common.copy")}
          </Button>
          <ErrorMessage error={copy.error} />
        </div>
      ) : null}
    </Section>
  );
}
