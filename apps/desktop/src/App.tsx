import { isMock } from "./api/client";
import { AppShell } from "./features/shell/AppShell";
import { OverlayApp } from "./features/voice/OverlayApp";
import { isOverlayRoute } from "./lib/overlay";

/** `#/overlay` renders the compact voice overlay (separate always-on-top window). */
export function App() {
  const previewEnabled =
    (import.meta.env.DEV || import.meta.env.MODE === "test") &&
    isMock &&
    !("__TAURI_INTERNALS__" in window) &&
    new URLSearchParams(window.location.search).get("preview") === "1";
  return isOverlayRoute(window.location.hash) ? <OverlayApp /> : <AppShell previewEnabled={previewEnabled} />;
}
