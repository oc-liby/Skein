import type { SessionOutputPayload } from "../api/types";

type OutputListener = (payload: SessionOutputPayload) => void;

const listeners = new Map<string, Set<OutputListener>>();

export const sessionOutputHub = {
  emit(payload: SessionOutputPayload): void {
    const set = listeners.get(payload.session_id);
    if (!set) return;
    for (const listener of [...set]) {
      listener(payload);
    }
  },

  subscribe(sessionId: string, listener: OutputListener): () => void {
    let set = listeners.get(sessionId);
    if (!set) {
      set = new Set();
      listeners.set(sessionId, set);
    }
    set.add(listener);
    return () => {
      const current = listeners.get(sessionId);
      if (!current) return;
      current.delete(listener);
      if (current.size === 0) {
        listeners.delete(sessionId);
      }
    };
  },

  clearForTests(): void {
    listeners.clear();
  },
};
