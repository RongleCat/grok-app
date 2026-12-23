/** @vitest-environment jsdom */
import { createRef } from "react";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createT } from "@/i18n";
import { useAppDialogs } from "@/hooks/useAppDialogs";
import { RewindTimelineModal } from "./RewindTimelineModal";

const t = createT("en");
afterEach(cleanup);

function propsFor(count: number) {
  return {
    locale: "en" as const,
    panelRef: createRef<HTMLDivElement>(),
    timeline: {
      sessionId: "a",
      points: Array.from({ length: count }, (_, promptIndex) => ({
        promptIndex,
        preview: `Turn ${promptIndex + 1}`,
      })),
    },
    onPick: vi.fn(),
    onClose: vi.fn(),
    busy: false,
  };
}

function rows() {
  return screen.getAllByRole("listitem");
}

describe("RewindTimelineModal", () => {
  it("mounts 32 of 1,000 turns, newest first, then adds one page at a time", async () => {
    const props = propsFor(1000);
    const user = userEvent.setup();
    render(<RewindTimelineModal {...props} />);
    expect(rows()).toHaveLength(32);
    expect(rows()[0]?.textContent).toContain("#1000");
    expect(rows().at(-1)?.textContent).toContain("#969");
    const more = screen.getByRole("button", { name: t("sidebar.showMore") });
    more.focus();
    await user.keyboard("{Enter}");
    expect(rows()).toHaveLength(64);
    expect(document.activeElement).toBe(screen.getByText("#968").closest("button"));
    await user.keyboard("{Enter}");
    expect(props.onPick).toHaveBeenCalledExactlyOnceWith(967, "Turn 968");
    fireEvent.click(more);
    expect(rows()).toHaveLength(96);
    expect(props.timeline.points[0]?.promptIndex).toBe(0);
  });

  it("keeps true prompt indices and disables only the newest point even if unsorted", () => {
    const props = propsFor(0);
    props.timeline.points = [
      { promptIndex: 71, preview: "Older" },
      { promptIndex: 100, preview: "Latest" },
      { promptIndex: 95, preview: "Earlier" },
    ];
    render(<RewindTimelineModal {...props} />);
    expect(rows().map((r) => r.textContent)).toEqual(["#101Latest", "#96Earlier", "#72Older"]);
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.queryByText(t("sidebar.showMore"))).toBeNull();
    fireEvent.click(screen.getByText("Latest"));
    expect(props.onPick).not.toHaveBeenCalled();
    fireEvent.click(screen.getByText("Earlier"));
    expect(props.onPick).toHaveBeenCalledExactlyOnceWith(95, "Earlier");
  });

  it("searches all pages by preview or exact displayed number and resets on reopen", () => {
    const props = propsFor(1000);
    const { rerender } = render(<RewindTimelineModal {...props} />);
    const search = screen.getByRole<HTMLInputElement>("textbox");
    const type = (value: string) => fireEvent.change(search, { target: { value } });
    fireEvent.click(screen.getByText(t("sidebar.showMore")));
    type("tUrN 1");
    expect(rows()).toHaveLength(32);
    type("#1");
    expect(rows()).toHaveLength(1);
    fireEvent.click(screen.getByText("#1"));
    expect(props.onPick).toHaveBeenCalledExactlyOnceWith(0, "Turn 1");
    type("#1000");
    expect(screen.getByText("#1000").closest("button")?.disabled).toBe(true);
    type("#1001");
    expect(screen.getByRole("status").textContent).toBe(t("search.noMatches"));
    type("turn");
    fireEvent.click(screen.getByText(t("sidebar.showMore")));
    rerender(<RewindTimelineModal {...props} timeline={null} />);
    rerender(<RewindTimelineModal {...props} />);
    expect(rows()).toHaveLength(32);
    expect(screen.getByRole<HTMLInputElement>("textbox").value).toBe("");
  });

  it("blocks navigation, picking and dismissal while busy", () => {
    const props = propsFor(33);
    render(<RewindTimelineModal {...props} busy />);
    for (const button of screen.getAllByRole<HTMLButtonElement>("button")) {
      expect(button.disabled).toBe(true);
    }
    expect(screen.getByRole<HTMLInputElement>("textbox").disabled).toBe(true);
    fireEvent.click(screen.getByText("#32"));
    fireEvent.click(screen.getByRole("presentation"));
    expect(props.onPick).not.toHaveBeenCalled();
    expect(props.onClose).not.toHaveBeenCalled();
  });

  it("keeps keyboard focus inside the dialog and lets Escape close a filtered list", async () => {
    const props = propsFor(33);
    const user = userEvent.setup();
    function Harness() {
      const { rewindTimeline, setRewindTimeline, rewindModalRef } = useAppDialogs();
      return (
        <>
          <button onClick={() => setRewindTimeline(props.timeline)}>Open</button>
          <RewindTimelineModal
            {...props}
            panelRef={rewindModalRef}
            timeline={rewindTimeline}
            onClose={() => setRewindTimeline(null)}
          />
        </>
      );
    }
    render(<Harness />);
    const trigger = screen.getByText("Open");
    await user.click(trigger);
    const close = screen.getByRole("button", { name: t("common.close") });
    await waitFor(() => expect(document.activeElement).toBe(close));
    await user.tab({ shift: true });
    expect(document.activeElement).toBe(screen.getByText(t("common.cancel")));
    await user.tab({ shift: true });
    await user.keyboard("{Enter}");
    expect(screen.queryByText(t("sidebar.showMore"))).toBeNull();
    expect(document.activeElement).toBe(screen.getByText("#1").closest("button"));
    await user.tab();
    await user.tab();
    await user.tab();
    expect(document.activeElement).toBe(screen.getByRole("textbox"));
    await user.keyboard("#3{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(document.activeElement).toBe(trigger);
    expect(props.onPick).not.toHaveBeenCalled();
  });
});
