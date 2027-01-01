/** @vitest-environment jsdom */
import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { createT } from "@/i18n";
import type { PermissionPayload } from "@/lib/session";
import { PermissionActions } from "./PermissionActions";

afterEach(cleanup);

const tr = createT("en");
const parent: PermissionPayload = {
  sessionId: "chat", rpcId: 0, toolCallId: "parent", toolName: "write",
  title: "Write", preview: "", scopeKey: "file",
  options: [
    { kind: "allow_once", optionId: "once" },
    { kind: "allow_always", optionId: "remember" },
    { kind: "reject_once", optionId: "block" },
  ],
};

function pendingDecision() {
  let fail!: (reason: Error) => void;
  const promise = new Promise<void>((_, reject) => { fail = reject; });
  return { promise, fail };
}

it.each([
  { sessionId: "chat", rpcId: 1 },
  { sessionId: "other", rpcId: 0 },
])("isolates a delayed rejection from the next request in $sessionId with id $rpcId", async (ids) => {
  const first = pendingDecision();
  const second = pendingDecision();
  const submit = vi.fn()
    .mockReturnValueOnce(first.promise)
    .mockReturnValueOnce(second.promise)
    .mockResolvedValueOnce(undefined);
  const view = (perm: PermissionPayload) => (
    <PermissionActions perm={perm} tr={tr} resolvePermission={submit} />
  );
  const once = () => screen.getByRole("button", { name: tr("perm.allowOnce") });
  const deny = () => screen.getByRole("button", { name: tr("perm.deny") });
  const session = () => screen.getByRole("button", { name: tr("perm.allowSession") });
  const { rerender } = render(view(parent));
  expect(once()).toHaveClass("perm-bar__btn--allow");
  expect(once()).toHaveAttribute("title", tr("perm.hintOnce"));
  fireEvent.click(once());
  expect(submit).toHaveBeenCalledWith(parent, "allow_once", "once");
  rerender(view({ ...parent }));
  expect(deny()).toBeDisabled();

  const next = { ...parent, ...ids, toolCallId: "child" };
  rerender(view(next));
  expect(deny()).toBeEnabled();
  fireEvent.click(deny());
  expect(submit).toHaveBeenLastCalledWith(next, "deny", "block");
  await act(async () => { first.fail(new Error("old request")); });
  expect(screen.queryByRole("alert")).toBeNull();
  expect(once()).toBeDisabled();
  expect(deny()).toBeDisabled();
  expect(session()).toBeDisabled();
  fireEvent.click(session());
  expect(submit).toHaveBeenCalledTimes(2);

  await act(async () => { second.fail(new Error("current request")); });
  expect(screen.getByRole("alert")).toHaveTextContent("current request");
  expect(session()).toBeEnabled();
  await act(async () => { fireEvent.click(session()); });
  expect(submit).toHaveBeenLastCalledWith(next, "allow_session", "remember");
  expect(screen.queryByRole("alert")).toBeNull();
  expect(session()).toBeEnabled();
});
