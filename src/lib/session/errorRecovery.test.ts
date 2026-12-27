import { describe, expect, it, vi } from "vitest";
import {
  automaticRetryDelayMs,
  isAutomaticallyRetryableError,
  runWithTransientRetry,
} from "./errorRecovery";

describe("session error recovery", () => {
  it("retries transient failures with bounded backoff", async () => {
    const operation = vi
      .fn<() => Promise<string>>()
      .mockRejectedValueOnce(new Error("request timed out"))
      .mockResolvedValue("ok");
    const sleep = vi.fn(async () => {});
    await expect(
      runWithTransientRetry({ operation, sleep }),
    ).resolves.toBe("ok");
    expect(operation).toHaveBeenCalledTimes(2);
    expect(sleep).toHaveBeenCalledWith(750);
    expect(automaticRetryDelayMs(2)).toBeNull();
  });

  it("surfaces permanent errors without retrying", async () => {
    const operation = vi.fn(async () => {
      throw new Error("AUTH_FAILED: 401 unauthorized");
    });
    await expect(
      runWithTransientRetry({ operation, sleep: vi.fn(async () => {}) }),
    ).rejects.toThrow("401");
    expect(operation).toHaveBeenCalledOnce();
  });

  it.each([
    { code: "NETWORK_PROVIDER", message: "rpc timeout" },
    { code: "QUOTA_EXCEEDED", message: "429 too many requests" },
    { code: "AGENT_CRASHED", message: "Agent process exited" },
    { code: "CONNECT_FAILED", message: "connection refused" },
  ])("classifies $message as transient", (error) => {
    expect(isAutomaticallyRetryableError(error)).toBe(true);
  });

  it.each([
    { code: "AUTH_FAILED", message: "401 unauthorized" },
    { code: "QUOTA_EXCEEDED", message: "free-usage-exhausted" },
    { code: "SANDBOX_BLOCKED", message: "permission denied" },
    { message: "turn cancelled by user_stop" },
    { message: "model is unsupported" },
  ])("keeps $message terminal", (error) => {
    expect(isAutomaticallyRetryableError(error)).toBe(false);
  });
});
