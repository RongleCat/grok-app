/** @vitest-environment jsdom */
import { cleanup, renderHook } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { createT } from "@/i18n";
import * as api from "@/lib/api";
import { recordTraceExport } from "@/lib/traceHistory";
import { useSessionExportText } from "./useSessionExportText";

vi.mock("@/lib/api", () => ({
  exportSessionBundle: vi.fn(),
  sessionTraceExport: vi.fn(),
}));
vi.mock("@/lib/traceHistory", () => ({ recordTraceExport: vi.fn() }));

afterEach(() => {
  cleanup();
  vi.resetAllMocks();
});

const tr = createT("en");
const cancelled = { ok: false, cancelled: true, path: null };

function renderExports() {
  const showToast = vi.fn();
  const setAppDialog = vi.fn();
  const { result } = renderHook(() =>
    useSessionExportText({
      session: { sessionId: "chat" },
      sessions: [],
      messages: [],
      projects: [],
      activeProject: null,
      tr,
      showToast,
      setAppDialog,
    }),
  );
  return { actions: result.current, showToast, setAppDialog };
}

it("skips completion and failure toasts when diagnostic save is cancelled", async () => {
  vi.mocked(api.exportSessionBundle).mockResolvedValue(cancelled);
  const { actions, showToast } = renderExports();
  await actions.exportSessionDiagnostic();
  expect(showToast.mock.calls).toEqual([[tr("session.exportBundle"), 2500]]);
});

it("keeps traces local by default and ignores cancelled saves even after upload consent", async () => {
  vi.mocked(api.sessionTraceExport).mockResolvedValue(cancelled);
  const { actions, showToast, setAppDialog } = renderExports();
  await actions.exportSessionTrace();
  expect(api.sessionTraceExport).toHaveBeenCalledWith("chat", { localOnly: true });
  actions.confirmExportSessionTraceUpload();
  expect(api.sessionTraceExport).toHaveBeenCalledTimes(1);
  expect(setAppDialog.mock.calls[0][0].kind).toBe("confirm");
  setAppDialog.mock.calls[0][0].onConfirm();
  await Promise.resolve();
  expect(api.sessionTraceExport).toHaveBeenLastCalledWith("chat", { localOnly: false });
  expect(showToast).not.toHaveBeenCalled();
  expect(recordTraceExport).not.toHaveBeenCalled();
});

it("records only successful traces and still reports real export failures", async () => {
  vi.mocked(api.sessionTraceExport)
    .mockResolvedValueOnce({ ok: true, path: "trace.tar.gz", sizeBytes: 12 })
    .mockResolvedValueOnce({ ok: false, path: null });
  const { actions, showToast } = renderExports();
  await actions.exportSessionTrace();
  await actions.exportSessionTrace();
  expect(recordTraceExport).toHaveBeenCalledTimes(1);
  expect(recordTraceExport).toHaveBeenCalledWith(
    expect.objectContaining({ path: "trace.tar.gz", sizeBytes: 12 }),
  );
  expect(showToast).toHaveBeenCalledWith(tr("session.exportTraceFail"));
});
