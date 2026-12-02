import { AnimatePresence, MotionConfig, motion } from "motion/react";
import { type ComponentType, lazy, Suspense, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { isDemo, isMock } from "../../api/client";
import { BRAND_LOGO_URL, BRAND_MARK } from "../../brand";
import { useAccounts, useAppVersion, useSettings } from "../../api/queries";
import { useSkinHead } from "../../hooks/useAvatarPreview";
import { backdropFlags } from "../../lib/backdrop";
import { usePttSoundCue } from "../../hooks/usePttSoundCue";
import { AppBackground } from "../appearance/backgrounds";
import { useDeepLinks } from "../../hooks/useDeepLinks";
import { Icon, type IconName } from "../../components/ui/Icon";
import { Toaster } from "../../components/ui/Toaster";
import { Badge } from "../../components/ui/feedback";
import { useApplyAppearance, useMotionPrefs, useMotionPreset } from "../../hooks/useAppearance";
import { INSTANT } from "../../lib/motion";
import { useBackendSync } from "../../hooks/useBackendSync";
import { SECTIONS, type Section, useNavStore } from "../../stores/navStore";
import { useRoomStore } from "../../stores/roomStore";
import { AccountsScreen } from "../accounts/AccountsScreen";
import { InstancesScreen } from "../instances/InstancesScreen";
import { PlayScreen } from "../play/PlayScreen";
import { SettingsScreen } from "../settings/SettingsScreen";
import { MultiplayerScreen } from "../rooms/MultiplayerScreen";
import { SkinsScreen } from "../skins/SkinsScreen";
import { VoiceHeaderToggle } from "../voice/VoicePanel";
import { VpnScreen } from "../vpn/VpnScreen";
import { UpdateBanner } from "../updates/UpdateBanner";
import { ChatScreen } from "../social/ChatScreen";
import { useSocialSync } from "../../hooks/useSocialSync";
import { useSocialStore } from "../../stores/socialStore";
import { TaskCenter } from "./TaskCenter";

const PreviewPanels =
  import.meta.env.DEV || import.meta.env.MODE === "test"
    ? lazy(() =>
        import("../preview/PreviewApp").then((m) => ({
          default: m.PreviewApp,
        })),
      )
    : null;

const ICONS: Record<Section, IconName> = {
  play: "play",
  instances: "layers",
  multiplayer: "users",
  vpn: "shield",
  chat: "send",
  skins: "shirt",
  accounts: "user",
  settings: "settings",
};

const SCREENS: Record<Section, ComponentType> = {
  play: PlayScreen,
  instances: InstancesScreen,
  multiplayer: MultiplayerScreen,
  vpn: VpnScreen,
  chat: ChatScreen,
  skins: SkinsScreen,
  accounts: AccountsScreen,
  settings: SettingsScreen,
};

/** Pixel logo from `public/logo.svg`; the letter mark if it fails to load. */
function BrandLogo() {
  const [failed, setFailed] = useState(false);
  if (failed)
    return (
      <span
        className="grid size-8 shrink-0 place-items-center rounded-lg bg-accent text-sm font-bold text-accent-fg"
        aria-hidden
      >
        {BRAND_MARK}
      </span>
    );
  return (
    <img
      src={BRAND_LOGO_URL}
      alt=""
      aria-hidden
      width={32}
      height={32}
      draggable={false}
      className="size-8 shrink-0 [image-rendering:pixelated]"
      onError={() => setFailed(true)}
    />
  );
}

function Sidebar({
  previewEnabled,
  previewOpen,
  onPreview,
  onNavigate,
}: {
  previewEnabled: boolean;
  previewOpen: boolean;
  onPreview: () => void;
  onNavigate: () => void;
}) {
  const { t } = useTranslation();
  const section = useNavStore((s) => s.section);
  const go = useNavStore((s) => s.go);
  const version = useAppVersion();
  const socialUnread = useSocialStore((s) => s.unread);
  const unread = useRoomStore((s) => s.unread);
  const { reduced } = useMotionPrefs();
  // Below `lg` (e.g. 1024px windows) the sidebar collapses to icons; labels stay for screen readers.
  return (
    <nav
      aria-label={t("nav.label")}
      data-testid="sidebar"
      className="shell-panel flex w-16 shrink-0 flex-col border-r border-border bg-panel px-2 py-4 lg:w-56 lg:px-3"
    >
      <div className="mb-6 flex items-center justify-center gap-2 lg:justify-start lg:px-3">
        <BrandLogo />
        <span className="sr-only text-lg font-semibold tracking-tight lg:not-sr-only">{t("app.title")}</span>
      </div>
      <ul className="flex flex-col gap-1">
        {SECTIONS.map((s) => {
          const active = s === section && !previewOpen;
          return (
            <li key={s}>
              <button
                type="button"
                aria-current={active ? "page" : undefined}
                onClick={() => {
                  onNavigate();
                  go(s);
                }}
                title={t(`nav.${s}`)}
                className={`relative flex h-10 w-full cursor-pointer items-center justify-center gap-3 rounded-lg px-3 text-sm font-medium transition-colors lg:justify-start ${
                  active ? "text-text" : "text-muted hover:bg-surface-2 hover:text-text"
                }`}
              >
                {active ? (
                  <motion.span
                    layoutId="nav-active"
                    className="absolute inset-0 rounded-lg bg-surface-2"
                    transition={reduced ? INSTANT : { type: "spring", stiffness: 500, damping: 40 }}
                  />
                ) : null}
                <span className="relative flex items-center gap-3">
                  <Icon name={ICONS[s]} />
                  <span className="sr-only lg:not-sr-only">{t(`nav.${s}`)}</span>
                  {(s === "multiplayer" ? unread : s === "chat" ? socialUnread : 0) > 0 && !active ? (
                    <span className="absolute -top-1.5 left-3 lg:static">
                      <Badge tone="accent">
                        <span
                          aria-label={t(s === "chat" ? "social.unreadBadge" : "rooms.chat.unread", {
                            n: s === "chat" ? socialUnread : unread,
                          })}
                        >
                          {s === "chat" ? socialUnread : unread}
                        </span>
                      </Badge>
                    </span>
                  ) : null}
                </span>
              </button>
            </li>
          );
        })}
      </ul>
      {previewEnabled ? (
        <button
          type="button"
          title={t("preview170.newFeatures")}
          aria-current={previewOpen ? "page" : undefined}
          onClick={onPreview}
          className={`mt-4 flex h-10 items-center justify-center gap-3 rounded-lg px-3 text-sm font-medium lg:justify-start ${previewOpen ? "bg-surface-2 text-accent" : "text-muted hover:bg-surface-2 hover:text-text"}`}
        >
          <Icon name="zap" />
          <span className="sr-only lg:not-sr-only">{t("preview170.newFeatures")}</span>
        </button>
      ) : null}
      <p className="mt-auto hidden px-3 text-xs text-muted lg:block">
        {t("app.version", {
          version: previewEnabled ? "1.7.0-preview" : (version.data ?? "…"),
        })}
        {isMock && !isDemo ? ` · ${t("app.mock")}` : ""}
      </p>
    </nav>
  );
}

function CurrentAccount({ onNavigate }: { onNavigate: () => void }) {
  const { t } = useTranslation();
  const go = useNavStore((s) => s.go);
  const accounts = useAccounts();
  const current = accounts.data?.find((a) => a.isDefault) ?? accounts.data?.[0];
  // The head of the account's skin fills the empty slot (initials without one).
  const head = useSkinHead(current ?? null);
  return (
    <button
      type="button"
      onClick={() => {
        onNavigate();
        go("accounts");
      }}
      className="flex h-9 cursor-pointer items-center gap-2 rounded-lg px-2 text-sm hover:bg-surface-2"
      title={t("header.accountHint")}
    >
      <span className="grid size-7 place-items-center overflow-hidden rounded-md bg-surface-2 text-xs font-semibold uppercase">
        {head ? (
          <img src={head} alt="" draggable={false} className="size-full object-cover" />
        ) : current ? (
          current.name.slice(0, 1)
        ) : (
          "?"
        )}
      </span>
      {current ? (
        <span className="hidden flex-col items-start leading-tight sm:flex">
          <span className="font-medium">{current.name}</span>
          <span className="text-xs text-muted">{t(`accounts.kind.${current.kind}`)}</span>
        </span>
      ) : (
        <span className="hidden text-muted sm:inline">
          {accounts.isPending ? t("common.loading") : t("header.noAccount")}
        </span>
      )}
      {current && !current.valid ? <Badge tone="danger">{t("accounts.invalid")}</Badge> : null}
    </button>
  );
}

export function AppShell({ previewEnabled = false }: { previewEnabled?: boolean }) {
  const { t } = useTranslation();
  useApplyAppearance();
  useBackendSync();
  useSocialSync();
  usePttSoundCue();
  useDeepLinks();
  const { reduced, light } = useMotionPrefs();
  const settings = useSettings();
  const { background } = backdropFlags(settings.data, light);
  const screen = useMotionPreset("screen");
  const section = useNavStore((s) => s.section);
  const [previewOpen, setPreviewOpen] = useState(false);
  useEffect(() => setPreviewOpen(false), [section]);
  const Screen = SCREENS[section];

  return (
    <MotionConfig reducedMotion={reduced ? "always" : "user"} transition={reduced ? INSTANT : undefined}>
      {background ? <AppBackground id={background} animate={!reduced} /> : null}
      <div className="flex h-full min-h-0 overflow-hidden bg-scrim">
        <Sidebar
          previewEnabled={previewEnabled}
          previewOpen={previewOpen}
          onPreview={() => setPreviewOpen(true)}
          onNavigate={() => setPreviewOpen(false)}
        />
        <div className="flex min-w-0 flex-1 flex-col">
          <header className="shell-panel flex h-14 shrink-0 items-center justify-between gap-4 border-b border-border bg-panel px-4 lg:px-6">
            <h1 className="truncate text-lg font-semibold tracking-tight">
              {previewOpen ? t("preview170.newFeatures") : t(`nav.${section}`)}
            </h1>
            <div className="flex shrink-0 items-center gap-2">
              <VoiceHeaderToggle />
              <TaskCenter />
              <CurrentAccount onNavigate={() => setPreviewOpen(false)} />
            </div>
          </header>
          <UpdateBanner />
          {previewEnabled ? (
            <div className="shrink-0 border-b border-warning/25 bg-warning/5 px-4 py-2 text-xs text-warning lg:px-6">
              {t("preview170.safety")}
            </div>
          ) : null}
          <main className="relative min-h-0 flex-1 overflow-x-hidden overflow-y-auto" data-testid="main">
            <AnimatePresence mode="wait" initial={false}>
              <motion.div
                key={previewOpen ? "preview170" : section}
                {...screen}
                className="mx-auto w-full max-w-5xl p-4 lg:p-6 2xl:max-w-6xl"
              >
                {previewEnabled && previewOpen && PreviewPanels ? (
                  <Suspense fallback={null}>
                    <PreviewPanels />
                  </Suspense>
                ) : (
                  <Screen />
                )}
              </motion.div>
            </AnimatePresence>
          </main>
        </div>
      </div>
      <Toaster />
    </MotionConfig>
  );
}
