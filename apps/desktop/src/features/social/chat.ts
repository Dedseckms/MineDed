// Pure helpers for the Telegram-style chat layout: ordering, grouping, labels.
import type { SocialHistory, SocialMessage } from "../../bindings";

/** Consecutive messages of one author within this window share a bubble group. */
export const GROUP_WINDOW_MS = 5 * 60 * 1000;

const PREVIEW_LENGTH = 120;

export interface MessageGroup {
  key: string;
  author: SocialMessage["author"];
  /** Written by the signed-in player (right-hand, accent bubble). */
  own: boolean;
  messages: SocialMessage[];
}

export type TimelineRow =
  | { kind: "day"; key: string; at: number }
  | { kind: "group"; key: string; group: MessageGroup };

export type DayLabel =
  | { key: "social.date.today" | "social.date.yesterday" }
  | { date: string };

/** Chat list preview: raw text or an i18n key with interpolation values. */
export type Preview =
  | { kind: "text"; text: string }
  | { kind: "key"; key: string; params: Record<string, string> };

function dayStart(value: Date): number {
  return new Date(value.getFullYear(), value.getMonth(), value.getDate()).getTime();
}

function dayKey(iso: string): string {
  const d = new Date(iso);
  return `${d.getFullYear()}-${d.getMonth()}-${d.getDate()}`;
}

/** Collapses whitespace so a multi-line message fits one list line. */
export function collapseText(text: string): string {
  const flat = text.replace(/\s+/g, " ").trim();
  return flat.length > PREVIEW_LENGTH
    ? `${flat.slice(0, PREVIEW_LENGTH - 1)}…`
    : flat;
}

/**
 * Oldest page first, messages oldest → newest, one entry per id
 * (an edited copy from a newer page wins). `history` pages arrive newest-first.
 */
export function chronological(pages: SocialHistory[]): SocialMessage[] {
  const byId = new Map<string, SocialMessage>();
  for (const page of [...pages].reverse())
    for (const message of page.messages) byId.set(message.id, message);
  return [...byId.values()].sort(
    (a, b) => Date.parse(a.createdAt) - Date.parse(b.createdAt),
  );
}

/**
 * Day separators plus author groups: same author, same day and no more than
 * `GROUP_WINDOW_MS` between consecutive messages.
 */
export function buildTimeline(
  messages: SocialMessage[],
  selfUuid: string,
): TimelineRow[] {
  const rows: TimelineRow[] = [];
  let day = "";
  let group: MessageGroup | null = null;
  let previousAt = 0;
  for (const message of messages) {
    const at = Date.parse(message.createdAt);
    const currentDay = dayKey(message.createdAt);
    if (currentDay !== day) {
      day = currentDay;
      group = null;
      rows.push({ kind: "day", key: `day-${currentDay}`, at });
    }
    if (
      group &&
      group.author.uuid === message.author.uuid &&
      at - previousAt <= GROUP_WINDOW_MS
    ) {
      group.messages.push(message);
    } else {
      group = {
        key: `group-${message.id}`,
        author: message.author,
        own: message.author.uuid === selfUuid,
        messages: [message],
      };
      rows.push({ kind: "group", key: group.key, group });
    }
    previousAt = at;
  }
  return rows;
}

/** "Today" / "Yesterday" keys or a locale date for older days. */
export function dayLabel(value: string | number, now: Date, locale: string): DayLabel {
  const at = dayStart(new Date(value));
  if (at === dayStart(now)) return { key: "social.date.today" };
  const yesterday = new Date(now);
  yesterday.setDate(yesterday.getDate() - 1);
  if (at === dayStart(yesterday)) return { key: "social.date.yesterday" };
  const date = new Date(value);
  return {
    date: date.toLocaleDateString(locale, {
      day: "numeric",
      month: "long",
      year: date.getFullYear() === now.getFullYear() ? undefined : "numeric",
    }),
  };
}

export function clockLabel(iso: string, locale: string): string {
  return new Date(iso).toLocaleTimeString(locale, {
    hour: "2-digit",
    minute: "2-digit",
  });
}

/** A bubble is either one message or a merged run of image messages. */
export type GroupSegment =
  | { kind: "message"; key: string; message: SocialMessage }
  | { kind: "images"; key: string; messages: SocialMessage[] };

/** Captionless image: consecutive ones share a single preview grid. */
export function imageOnly(message: SocialMessage): boolean {
  return (
    !message.deleted &&
    message.content.type === "attachment" &&
    !message.content.caption &&
    message.content.attachment.mime.startsWith("image/")
  );
}

/** Splits a group into single bubbles and runs of image previews. */
export function segmentsOf(messages: SocialMessage[]): GroupSegment[] {
  const out: GroupSegment[] = [];
  for (const message of messages) {
    const previous = out.at(-1);
    if (imageOnly(message)) {
      if (previous?.kind === "images") previous.messages.push(message);
      else
        out.push({
          kind: "images",
          key: `images-${message.id}`,
          messages: [message],
        });
    } else out.push({ kind: "message", key: message.id, message });
  }
  return out;
}

/** One run of a message body: plain text, or a link worth clicking. */
export type TextSegment =
  | { kind: "text"; key: string; value: string }
  | { kind: "link"; key: string; value: string; href: string };

/**
 * Trailing punctuation belongs to the sentence, not to the URL
 * ("look at https://example.com." keeps the dot outside the link).
 */
function trimTail(tail: string): string {
  let end = tail.length;
  while (end > 0 && ".,;:!?'\"".includes(tail[end - 1] as string)) end -= 1;
  // A closing bracket is part of the URL only when the URL opened it.
  for (const [open, close] of [
    ["(", ")"],
    ["[", "]"],
  ] as const) {
    for (let guard = 0; guard < tail.length; guard += 1) {
      const head = tail.slice(0, end);
      if (!head.endsWith(close)) break;
      const opened = head.split(open).length - 1;
      const closed = head.split(close).length - 1;
      if (opened >= closed) break;
      end -= 1;
    }
  }
  return tail.slice(0, end);
}

/** `www.` has no scheme in the text, but browsers and opener need one. */
function hrefOf(url: string): string {
  return /^www\./i.test(url) ? `https://${url}` : url;
}

// A scheme is required, so plain "example.com" stays ordinary text; the body
// stops at whitespace or at a character that cannot appear unescaped in a URL.
const LINK_PATTERN = /(?:https?:\/\/|www\.)[^\s<>"'`]+/gi;

/** Splits a message body into plain text and clickable http(s) links. */
export function splitLinks(text: string): TextSegment[] {
  const out: TextSegment[] = [];
  let cursor = 0;
  for (const match of text.matchAll(LINK_PATTERN)) {
    const start = match.index;
    const label = trimTail(match[0]);
    if (label.length === 0) continue;
    if (start > cursor)
      out.push({
        kind: "text",
        key: `text-${cursor}`,
        value: text.slice(cursor, start),
      });
    out.push({
      kind: "link",
      key: `link-${start}`,
      value: text.slice(start, start + label.length),
      href: hrefOf(label),
    });
    cursor = start + label.length;
  }
  if (cursor < text.length)
    out.push({ kind: "text", key: `text-${cursor}`, value: text.slice(cursor) });
  return out;
}

export function previewOf(message: SocialMessage | null): Preview | null {
  if (!message) return null;
  if (message.deleted)
    return { kind: "key", key: "social.deleted", params: {} };
  const content = message.content;
  if (content.type === "text")
    return { kind: "text", text: collapseText(content.text) };
  if (content.type === "attachment")
    return {
      kind: "key",
      key: "social.previewFile",
      params: { name: content.attachment.fileName },
    };
  if (content.type === "roomInvite")
    return {
      kind: "key",
      key: "social.roomInvite",
      params: { code: content.code },
    };
  return { kind: "key", key: "social.previewPack", params: { name: content.name } };
}
