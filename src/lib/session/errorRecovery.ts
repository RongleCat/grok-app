import { resolveErrorDeckCode } from "../errorDeck";
import type { TurnErrorPayload } from "./types";

/** 自动恢复只处理无需用户改变输入或权限的临时故障。 */
export const AUTOMATIC_RETRY_DELAYS_MS = [750, 2_000] as const;
export const MAX_AUTOMATIC_RETRIES = AUTOMATIC_RETRY_DELAYS_MS.length;

export type ErrorRecoveryInput = Pick<
  TurnErrorPayload,
  "code" | "message" | "content" | "upstream" | "recovery"
>;

function errorText(input: ErrorRecoveryInput): string {
  return [input.code, input.message, input.content, input.upstream]
    .filter(Boolean)
    .join("\n");
}

function hasPermanentProviderReason(text: string): boolean {
  return /model.{0,40}(?:404|not found|unsupported|not allowed)|(?:404|unsupported).{0,40}model|invalid (?:model|request)|allowed_models/i.test(
    text,
  );
}

/** 分类与错误卡片共用同一套规则，避免提示可重试但策略不重试。 */
export function isAutomaticallyRetryableError(
  input: ErrorRecoveryInput | unknown,
): boolean {
  const value: ErrorRecoveryInput =
    input instanceof Error
      ? { message: input.message }
      : typeof input === "string"
        ? { message: input }
        : ((input ?? {}) as ErrorRecoveryInput);
  if (value.recovery === "transient") return true;
  if (value.recovery === "terminal") return false;
  const text = errorText(value);
  if (hasPermanentProviderReason(text)) return false;
  if (/turn_cancelled|turn cancelled|user_stop|permission_denied|sandbox_blocked/i.test(text)) {
    return false;
  }
  const deck = resolveErrorDeckCode(value.code, text);
  if (deck === "TURN_TIMEOUT" || deck === "AGENT_DISCONNECTED") return true;
  if (deck === "NETWORK_PROVIDER" || deck === "AGENT_CRASHED") return true;
  if (deck === "RATE_LIMITED") return true;
  if (deck === "CONNECT_FAILED") {
    return /timed?\s*out|timeout|econnrefused|connection refused|channel closed|transport|stream (?:closed|disconnected)|broken pipe|econnreset/i.test(
      text,
    );
  }
  return deck === "GENERIC" && /timed?\s*out|timeout/i.test(text);
}

export function automaticRetryDelayMs(attempt: number): number | null {
  return AUTOMATIC_RETRY_DELAYS_MS[attempt] ?? null;
}

export type RetrySleep = (delayMs: number) => Promise<void>;

const defaultSleep: RetrySleep = (delayMs) =>
  new Promise((resolve) => setTimeout(resolve, delayMs));

/** 有界重试 helper；每次退避都可由调用方注入时钟测试。 */
export async function runWithTransientRetry<T>(opts: {
  operation: () => Promise<T>;
  isRetryable?: (error: unknown) => boolean;
  delaysMs?: readonly number[];
  sleep?: RetrySleep;
  onRetry?: (error: unknown, attempt: number) => void;
}): Promise<T> {
  const delays = opts.delaysMs ?? AUTOMATIC_RETRY_DELAYS_MS;
  const retryable = opts.isRetryable ?? isAutomaticallyRetryableError;
  const sleep = opts.sleep ?? defaultSleep;
  let attempt = 0;
  for (;;) {
    try {
      return await opts.operation();
    } catch (error) {
      if (attempt >= delays.length || !retryable(error)) throw error;
      opts.onRetry?.(error, attempt + 1);
      await sleep(delays[attempt]!);
      attempt += 1;
    }
  }
}

