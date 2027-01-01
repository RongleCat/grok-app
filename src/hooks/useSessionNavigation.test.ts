/** @vitest-environment jsdom */
import "@/test/jsdomStubs";
import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { sessionShellStore } from "@/lib/sessionShellStore";
import { sessionTranscriptStore as store } from "@/lib/sessionTranscriptStore";
import { createSessionNavHost, useSessionNavigation } from "./useSessionNavigation";

vi.mock("@/lib/api", () => ({ sessionPrewarm: vi.fn() }));

afterEach(() => {
  cleanup();
  store.resetForTests();
  sessionShellStore.resetForTests();
});

it.each([true, false])("only stashes a surviving chat when leaving for a draft (deleted=%s)", async (deleted) => {
  const host = createSessionNavHost();
  host.chrome.goToChat = host.chrome.closePhoneDrawerIfNeeded = vi.fn();
  host.catalog.rejectUnusable = () => false;
  host.catalog.setActiveProject = vi.fn();
  host.draft.startWelcomeIntro = host.draft.setAutomationSetup = vi.fn();
  host.draft.resetUsageAndClock = host.draft.resetPlanAndGates = vi.fn();
  host.draft.newChatTitle = () => "draft";
  host.composer.stashLeaving = vi.fn();
  host.composer.restoreForNewChat = host.composer.clearDraftQueue = host.composer.requestFocus = vi.fn();
  host.plan.stashLeaving = vi.fn();
  const viewing = { current: "chat" as string | null };
  store.setViewingIdResolver(() => viewing.current);
  store.setMessages([{ id: "a", role: "assistant", content: "reply" }]);
  store.finishJournalLoad("chat");
  const { result } = renderHook(() => useSessionNavigation({
    hostRef: { current: host }, focusedSessionId: "chat",
    viewingSessionIdRef: viewing, bumpViewEpoch: vi.fn(),
  }));
  if (deleted) store.deleteSession("chat");
  await act(async () => { await result.current.newChat(null); });
  expect(viewing.current).toBeNull();
  expect(store.getMessages()).toEqual([]);
  expect(store.getCached("chat")?.[0]?.content).toBe(deleted ? undefined : "reply");
  expect(store.isJournalHydrated("chat")).toBe(!deleted);
  expect(host.composer.stashLeaving).toHaveBeenCalledTimes(deleted ? 0 : 1);
  expect(host.plan.stashLeaving).toHaveBeenCalledTimes(deleted ? 0 : 1);
});
