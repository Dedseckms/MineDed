// @vitest-environment node
import { describe, expect, it } from "vitest";
import { api, isMock, unwrap } from "./client";

describe("Mock client without a browser window", () => {
  it("loads ordinary mock commands without entering the browser-only preview override", async () => {
    expect(typeof window).toBe("undefined");
    expect(isMock).toBe(true);
    expect(typeof await api.appVersion()).toBe("string");
    expect(await api.appVersion()).not.toBe("1.7.0-preview");
    expect(unwrap(await api.settingsGet()).language).toBe("ru");
  });
});
