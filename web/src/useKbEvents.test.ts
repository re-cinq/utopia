import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { QueryClient } from "@tanstack/react-query";
import { SETTLE_MS, createInvalidationCoalescer, useKbEvents } from "./useKbEvents";

// Runs the hook's effect in the Node environment; the real QueryClient records which keys get invalidated.
const hooks = vi.hoisted(() => ({
  effects: [] as Array<() => void | (() => void)>,
  client: undefined as unknown,
}));
vi.mock("react", async (importOriginal) => ({
  ...await importOriginal<typeof import("react")>(),
  useEffect: (effect: () => void | (() => void)) => hooks.effects.push(effect),
}));
vi.mock("@tanstack/react-query", async (importOriginal) => ({
  ...await importOriginal<typeof import("@tanstack/react-query")>(),
  useQueryClient: () => hooks.client,
}));

class FakeEventSource {
  static latest: FakeEventSource;
  listeners = new Map<string, Set<() => void>>();
  constructor(readonly url: string) {
    FakeEventSource.latest = this;
  }
  addEventListener(type: string, listener: () => void) {
    this.listeners.set(type, (this.listeners.get(type) ?? new Set()).add(listener));
  }
  removeEventListener(type: string, listener: () => void) {
    this.listeners.get(type)?.delete(listener);
  }
  emit(type: string) {
    for (const listener of this.listeners.get(type) ?? []) listener();
  }
  close() {}
}

describe("a burst of events buys one refetch", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("the same key pushed many times inside the settle window invalidates once", () => {
    const seen: unknown[] = [];
    const { push } = createInvalidationCoalescer((key) => seen.push(key), 300);
    for (let i = 0; i < 12; i++) push(["graph"]);
    expect(seen).toEqual([]);
    vi.advanceTimersByTime(299);
    expect(seen).toEqual([]);
    vi.advanceTimersByTime(1);
    expect(seen).toEqual([["graph"]]);
  });

  it("different keys in one burst each invalidate once, in arrival order", () => {
    const seen: unknown[] = [];
    const { push } = createInvalidationCoalescer((key) => seen.push(key), 300);
    push(["documents", "kb"], ["graph"]);
    push(["graph"]);
    push(["review", "kb"]);
    vi.advanceTimersByTime(300);
    expect(seen).toEqual([["documents", "kb"], ["graph"], ["review", "kb"]]);
  });

  it("a burst after the window is a new burst", () => {
    const seen: unknown[] = [];
    const { push } = createInvalidationCoalescer((key) => seen.push(key), 300);
    push(["graph"]);
    vi.advanceTimersByTime(300);
    push(["graph"]);
    vi.advanceTimersByTime(300);
    expect(seen).toEqual([["graph"], ["graph"]]);
  });

  it("a broader key covers a narrower queued key regardless of their arrival order", () => {
    for (const keys of [
      [["graph", "kb"], ["graph"]],
      [["graph"], ["graph", "kb"]],
    ]) {
      const seen: unknown[] = [];
      const { push, flush } = createInvalidationCoalescer((key) => seen.push(key), 300);
      for (const key of keys) push(key);
      flush();
      expect(seen).toEqual([["graph"]]);
    }
  });

  it("flushing on unmount delivers what was pending instead of dropping it", () => {
    const seen: unknown[] = [];
    const { push, flush } = createInvalidationCoalescer((key) => seen.push(key), 300);
    push(["pending", "kb"]);
    flush();
    expect(seen).toEqual([["pending", "kb"]]);
    vi.advanceTimersByTime(300);
    expect(seen).toEqual([["pending", "kb"]]);
  });
});

describe("KB events invalidate the reads their domain touches", () => {
  const kbId = "kb-a";
  let invalidated: unknown[];
  let source: FakeEventSource;
  let unmount: (() => void) | void;

  beforeEach(() => {
    vi.useFakeTimers();
    vi.stubGlobal("EventSource", FakeEventSource);
    hooks.effects = [];
    invalidated = [];
    const client = new QueryClient();
    vi.spyOn(client, "invalidateQueries").mockImplementation(async (filters) => {
      invalidated.push(filters?.queryKey);
    });
    hooks.client = client;
    useKbEvents(kbId);
    unmount = hooks.effects.pop()?.();
    source = FakeEventSource.latest;
  });
  afterEach(() => {
    unmount?.();
    vi.clearAllTimers();
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("a review event invalidates reviewSummary and reviewHistory", () => {
    source.emit("review");
    vi.advanceTimersByTime(SETTLE_MS);
    expect(invalidated).toEqual(
      expect.arrayContaining([["reviewSummary", kbId], ["reviewHistory", kbId]]),
    );
  });

  it("a graph event invalidates entity, ontology, kbOne and readiness", () => {
    source.emit("graph");
    vi.advanceTimersByTime(SETTLE_MS);
    expect(invalidated).toEqual(
      expect.arrayContaining([["entity", kbId], ["ontology", kbId], ["kbOne", kbId], ["readiness", kbId]]),
    );
  });

  it("an ontology_proposals event invalidates storedProposals, questions and questionReport", () => {
    source.emit("ontology_proposals");
    vi.advanceTimersByTime(SETTLE_MS);
    expect(invalidated).toEqual(
      expect.arrayContaining([["storedProposals", kbId], ["questions", kbId], ["questionReport", kbId]]),
    );
  });

  it("a document event invalidates docDetail and docExtractions by head and docCount for the kb", () => {
    source.emit("document");
    vi.advanceTimersByTime(SETTLE_MS);
    expect(invalidated).toEqual(
      expect.arrayContaining([["docDetail"], ["docExtractions"], ["docCount", kbId]]),
    );
  });

  it("a source event invalidates the documents of the kb", () => {
    source.emit("source");
    vi.advanceTimersByTime(SETTLE_MS);
    expect(invalidated).toEqual(expect.arrayContaining([["sources", kbId], ["documents", kbId]]));
  });

  it("a reconnect invalidates the keys of every domain", () => {
    source.emit("error");
    source.emit("open");
    expect(invalidated).toEqual(
      expect.arrayContaining([["reviewSummary", kbId], ["entity", kbId], ["alerts"], ["jobs"]]),
    );
  });
});
