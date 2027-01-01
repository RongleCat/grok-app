/** @vitest-environment jsdom */
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import * as api from "@/lib/api";
import { useSettingsModel } from "@/providers/SettingsModelContext";
import { OpenLocationButton } from "./OpenLocationButton";
import { SettingsPage, type SettingsPageProps } from "./SettingsPage";

vi.mock("@/components/settings/GeneralSection", () => ({
  GeneralSection: () => <span>{useSettingsModel().editors[0]?.label}</span>,
}));

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function mount(page: string) {
  if (page === "SettingsPage") {
    const props = {
      section: "general",
      locale: "en",
      theme: "light",
    } as SettingsPageProps;
    return render(<SettingsPage {...props} />);
  }
  return render(
    <OpenLocationButton
      path="/"
      target="finder"
      onTargetChange={vi.fn()}
      labels={{
        openLocation: "Open",
        openHint: "Open",
        openMenu: "Options",
        finder: "Finder",
        systemDefault: "Default",
        copyPath: "Copy",
      }}
    />,
  );
}

it.each(["OpenLocationButton", "SettingsPage"])(
  "%s releases late editor listeners without disturbing the next mount",
  async (page) => {
    vi.spyOn(api, "isTauri").mockReturnValue(true);
    vi.spyOn(api, "editorsList").mockResolvedValue({ editors: [] });
    const stopOld = vi.fn();
    const stopCurrent = vi.fn();
    let finish!: (off: () => void) => void;
    const delayed = new Promise<() => void>((resolve) => {
      finish = resolve;
    });
    const listen = vi
      .spyOn(api, "listen")
      .mockReturnValueOnce(delayed)
      .mockResolvedValueOnce(stopCurrent);

    mount(page).unmount();
    const current = mount(page);
    expect(listen.mock.calls.map(([event]) => event)).toEqual([
      "editors://updated",
      "editors://updated",
    ]);
    // An event can arrive after unmount but before the IPC reply.
    const readStale = vi.fn(() => []);
    listen.mock.calls[0][1]({
      get editors() {
        return readStale();
      },
    });
    expect(readStale).not.toHaveBeenCalled();
    await act(async () => finish(stopOld));
    expect(stopOld).toHaveBeenCalledOnce();
    expect(stopCurrent).not.toHaveBeenCalled();

    act(() => {
      listen.mock.calls[1][1]({
        editors: [
          { id: "test", label: "Test editor", command: "test", available: true },
        ],
        finderIcon: "finder.png",
      });
    });
    if (page === "SettingsPage") {
      expect(current.getByText("Test editor")).toBeTruthy();
    } else {
      expect(current.container.querySelector("img")?.getAttribute("src")).toBe(
        "finder.png",
      );
    }
    await act(async () => current.unmount());
    expect(stopOld).toHaveBeenCalledOnce();
    expect(stopCurrent).toHaveBeenCalledOnce();
  },
);
