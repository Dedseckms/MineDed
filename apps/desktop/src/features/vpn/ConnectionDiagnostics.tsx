import { useState } from "react";
import { useMutation } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { api, unwrap } from "../../api/client";
import { Button } from "../../components/ui/Button";
import { Section } from "../../components/ui/Card";
import { Badge, ErrorMessage } from "../../components/ui/feedback";

export function ConnectionDiagnostics() {
  const { t, i18n } = useTranslation();
  const [open, setOpen] = useState(false);
  const check = useMutation({ mutationFn: async () => unwrap(await api.vpnDiagnose()) });
  const tone = (state: string) =>
    state === "ok" ? "accent" : state === "warning" ? "warning" : state === "failed" ? "danger" : "neutral";
  return (
    <Section title={t("connectionDiagnostics.title")}>
      <p className="text-sm text-muted">{t("connectionDiagnostics.hint")}</p>
      <Button
        size="sm"
        className="mt-3"
        aria-expanded={open}
        loading={check.isPending}
        onClick={() => {
          setOpen(true);
          check.mutate();
        }}
      >
        {t("connectionDiagnostics.run")}
      </Button>
      {open ? (
        <div className="mt-3 space-y-3">
          <ErrorMessage error={check.error} />
          <ul className="space-y-2">
            {check.data?.checks.map((item) => (
              <li key={item.id} className="rounded-lg bg-surface-2 p-3">
                <div className="flex items-center justify-between gap-3">
                  <span className="text-sm font-medium">
                    {i18n.exists(`connectionDiagnostics.labels.${item.id}`)
                      ? t(`connectionDiagnostics.labels.${item.id}`)
                      : t("connectionDiagnostics.other")}
                  </span>
                  <div className="flex items-center gap-2">
                    {item.latencyMs !== null ? (
                      <span className="text-xs tabular-nums text-muted">
                        {t("connectionDiagnostics.latency", { ms: item.latencyMs })}
                      </span>
                    ) : null}
                    <Badge tone={tone(item.state)}>
                      {t(
                        `connectionDiagnostics.states.${["ok", "warning", "failed", "skipped"].includes(item.state) ? item.state : "skipped"}`,
                      )}
                    </Badge>
                  </div>
                </div>
                <p className="mt-1 text-xs text-muted">
                  {i18n.exists(item.messageKey) ? t(item.messageKey) : t("connectionDiagnostics.unavailable")}
                </p>
              </li>
            ))}
          </ul>
        </div>
      ) : null}
    </Section>
  );
}
