// @vitest-environment happy-dom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { LinkedText } from "./LinkedText";

const openUrl = vi.hoisted(() => vi.fn(async () => {}));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl }));

const i18n = (await import("../i18n")).default;

beforeEach(() => openUrl.mockClear());
afterEach(() => cleanup());

describe("LinkedText", () => {
  it("renders a message without links as bare text", () => {
    const { container } = render(<LinkedText text="hello there" />);
    expect(container.textContent).toBe("hello there");
    expect(container.querySelector("button")).toBeNull();
  });

  it("turns a url into a button that opens the system browser", () => {
    render(<LinkedText text="mods: https://modrinth.com/mod/sodium" />);
    const link = screen.getByRole("button", {
      name: i18n.t("social.openLink", { url: "https://modrinth.com/mod/sodium" }),
    });
    expect(link.textContent).toBe("https://modrinth.com/mod/sodium");
    fireEvent.click(link);
    expect(openUrl).toHaveBeenCalledWith("https://modrinth.com/mod/sodium");
  });

  it("opens www. links with an explicit https scheme", () => {
    render(<LinkedText text="www.example.com" />);
    fireEvent.click(screen.getByRole("button"));
    expect(openUrl).toHaveBeenCalledWith("https://www.example.com");
  });
});

describe("selection", () => {
  it("marks message text as selectable in both plain and linked bodies", () => {
    // body has user-select: none, so chat text opts back in via .selectable.
    const { container, unmount } = render(<LinkedText text="plain words" />);
    expect(container.firstElementChild?.classList.contains("selectable")).toBe(true);
    unmount();
    const second = render(<LinkedText text="see https://example.com" />);
    // Plain runs are spans, links are buttons; both must stay selectable.
    for (const node of second.container.querySelectorAll("p span, p button"))
      expect(node.classList.contains("selectable")).toBe(true);
  });
});
