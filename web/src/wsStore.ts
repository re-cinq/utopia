// Current workspace / knowledge library selection: persisted in localStorage, subscribed via useSyncExternalStore.
export function withLocalStorage<T>(access: (storage: Storage) => T): T | undefined {
  try {
    return access(localStorage);
  } catch {
    // The browser can throw before the storage object is even reached; the UI can still use in-memory state.
    return undefined;
  }
}

function makeStore(key: string) {
  let current = withLocalStorage((storage) => storage.getItem(key)) ?? null;
  const listeners = new Set<() => void>();
  return {
    get: () => current,
    clear: () => {
      current = null;
      withLocalStorage((storage) => storage.removeItem(key));
      listeners.forEach((l) => l());
    },
    set: (id: string) => {
      current = id;
      withLocalStorage((storage) => storage.setItem(key, id));
      listeners.forEach((l) => l());
    },
    subscribe: (l: () => void) => {
      listeners.add(l);
      return () => {
        listeners.delete(l);
      };
    },
  };
}

export const wsStore = makeStore("utopia.ws");
export const kbStore = makeStore("utopia.kb");
