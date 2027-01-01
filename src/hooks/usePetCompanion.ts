/**
 * Main-window bridge: compute pet focus and push it to the overlay.
 *
 * liveMap is subscribed outside React render. Unread-clear is a separate
 * window event — idle liveMap rows do not notify subscribeMap.
 */
import { useEffect, useRef } from "react";
import { startPetFocusBridge } from "@/lib/pet/petFocusBridge";
import type { PetFocusSession } from "@/lib/pet";
import {
  PET_COMPOSING_HOLD_MS,
  petBubbleDismissMs,
  petIsComposing,
  petStageSnippetStore,
} from "@/lib/pet";
import { listen } from "@/lib/api/host";
import { petPrefsGet, petPushFocus, petPushTasks } from "@/lib/api/pet";
import type { PetPrefs } from "@/lib/api/pet";
import type { StreamPayload } from "@/lib/session";
import { isSessionBusy } from "@/lib/session/types";
import { sessionTranscriptStore } from "@/lib/sessionTranscriptStore";
import { sessionLiveMapStore } from "@/lib/sessionLiveMapStore";
import { composerDraftStore } from "@/lib/composerDraftStore";

/** Tauri can finish registering after a preference change or unmount. */
function watchPetEvent<T>(event: string, handler: (payload: T) => void) {
  let stopped = false;
  const registration = listen<T>(event, (payload) => {
    if (!stopped) handler(payload);
  }).catch((error) => {
    if (!stopped) console.warn("[pet] listener failed", event, error);
  });
  return () => {
    stopped = true;
    void registration.then((unlisten) => unlisten?.()).catch((error) => {
      console.warn("[pet] listener cleanup failed", event, error);
    });
  };
}

function isLive(sessionId: string): boolean {
  const snap = sessionLiveMapStore.getSnapshot(sessionId);
  return !!snap && (snap.awaitingPermission || isSessionBusy(snap.state));
}

function startTracking(
  getSessions: () => readonly PetFocusSession[],
  getDismissMs: () => number,
) {
  let lastTypeAt = 0;
  let composingTimer: ReturnType<typeof setTimeout> | undefined;
  const bridge = startPetFocusBridge({
    isEnabled: () => true,
    getSessions,
    getDismissMs,
    getComposing: () => petIsComposing({
      empty: composerDraftStore.getMetaSnapshot().empty,
      lastTypeAt,
      now: Date.now(),
    }),
    push: (focus) => { void petPushFocus(focus); },
    pushTasks: (tasks) => { void petPushTasks(tasks); },
  });
  const unsubDraft = composerDraftStore.subscribeMeta(() => {
    lastTypeAt = Date.now();
    clearTimeout(composingTimer);
    composingTimer = setTimeout(bridge.tick, PET_COMPOSING_HOLD_MS + 40);
    bridge.tick();
  });
  const unsubEviction = sessionTranscriptStore.subscribeEviction((id) => {
    petStageSnippetStore.clear(id);
  });
  const unsubStream = watchPetEvent<StreamPayload>("session://stream", (chunk) => {
    if (!chunk?.sessionId || sessionTranscriptStore.wasDeleted(chunk.sessionId)) return;
    const snap = sessionLiveMapStore.getSnapshot(chunk.sessionId);
    if (petStageSnippetStore.applyStream(chunk, snap?.startedAt ?? 0, Date.now(), isLive)) {
      bridge.tick();
    }
  });
  return {
    tick: bridge.tick,
    stop() {
      unsubStream();
      unsubEviction();
      unsubDraft();
      clearTimeout(composingTimer);
      bridge.stop();
      petStageSnippetStore.clearAll();
    },
  };
}

export function usePetCompanion(opts: {
  host: boolean;
  sessions: readonly PetFocusSession[];
}): void {
  const sessionsRef = useRef(opts.sessions);
  sessionsRef.current = opts.sessions;

  useEffect(() => {
    if (!opts.host) return;
    // A new session can stream before it appears in the catalog. Only a
    // confirmed deletion may remove its snippet on a catalog refresh.
    for (const id of Object.keys(petStageSnippetStore.getMap())) {
      if (sessionTranscriptStore.wasDeleted(id)) petStageSnippetStore.clear(id);
    }
  }, [opts.host, opts.sessions]);

  useEffect(() => {
    if (!opts.host) return;
    let gone = false;
    let receivedPrefs = false;
    let tracking: ReturnType<typeof startTracking> | undefined;
    let dismissMs: number;
    const applyPrefs = (prefs: PetPrefs) => {
      dismissMs = petBubbleDismissMs(prefs);
      if (!prefs.enabled) {
        tracking?.stop();
        tracking = undefined;
      } else if (!tracking) {
        tracking = startTracking(() => sessionsRef.current, () => dismissMs);
      } else {
        tracking.tick();
      }
    };
    const unsubPrefs = watchPetEvent<PetPrefs>("pet://prefs", (prefs) => {
      if (!prefs) return;
      receivedPrefs = true;
      applyPrefs(prefs);
    });
    // A live preference event outranks a late startup snapshot.
    void petPrefsGet().then((prefs) => {
      if (!gone && !receivedPrefs) applyPrefs(prefs);
    }).catch((error) => {
      if (!gone) console.warn("[pet] unable to load preferences", error);
    });

    return () => {
      gone = true;
      unsubPrefs();
      tracking?.stop();
    };
  }, [opts.host]);
}
