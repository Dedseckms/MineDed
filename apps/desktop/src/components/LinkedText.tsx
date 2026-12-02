import { useTranslation } from "react-i18next";

import { openExternal } from "../lib/openExternal";
import { splitLinks } from "../features/social/chat";

/**
 * Plain text with clickable http(s) links. Text runs stay plain spans; a link
 * is a button, not an anchor, because the webview ignores `target` and the
 * opener plugin is the only way out to the system browser.
 */
export function LinkedText({ text }: { text: string }) {
  const { t } = useTranslation();
  const segments = splitLinks(text);
  // No link: render the original string so plain messages stay untouched.
  if (segments.every((segment) => segment.kind === "text"))
    return <span className="selectable">{text}</span>;
  return (
    <>
      {segments.map((segment) =>
        segment.kind === "text" ? (
          <span key={segment.key}>{segment.value}</span>
        ) : (
          <button
            key={segment.key}
            type="button"
            title={segment.href}
            aria-label={t("social.openLink", { url: segment.value })}
            className="selectable inline cursor-pointer break-all text-left underline underline-offset-2 hover:opacity-80"
            onClick={() => void openExternal(segment.href)}
          >
            {segment.value}
          </button>
        ),
      )}
    </>
  );
}
