import { beforeEach, describe, expect, it, vi } from "vitest";
import type { QueryKey } from "@tanstack/react-query";
import { createQueryClient } from "./queryClient";
import { DEFAULT_STALE_MS } from "./queryDefaults";
import type { Domain } from "./queryGroups";
import { toast } from "./ui/toast";

vi.mock("./ui/toast", () => ({ toast: { error: vi.fn(), success: vi.fn(), info: vi.fn() } }));

const SEEDED_KEYS: QueryKey[] = [
  ["reviewSummary", "kb1"],
  ["review", "kb1", "pending", 0],
  ["review", "kb2"],
  ["ontology", "kb1"],
  ["me"],
  ["myKbs", "ws1"],
];

function seededClient(currentKb: string | undefined) {
  const client = createQueryClient(() => currentKb);
  for (const key of SEEDED_KEYS) client.setQueryData(key, "cached");
  return client;
}

function invalidationByKey(client: ReturnType<typeof createQueryClient>): Record<string, boolean | undefined> {
  return Object.fromEntries(SEEDED_KEYS.map((key) => [JSON.stringify(key), client.getQueryState(key)?.isInvalidated]));
}

async function runMutation(client: ReturnType<typeof createQueryClient>, invalidates: readonly Domain[], succeeds: boolean) {
  const mutation = client.getMutationCache().build(client, {
    mutationFn: async () => {
      if (!succeeds) throw new Error("boom");
      return 1;
    },
    meta: { invalidates },
  });
  await mutation.execute(undefined).catch(() => undefined);
}

describe("createQueryClient mutation invalidation", () => {
  it("invalidates kb1 review keys and leaves kb2 and ontology valid when review mutation succeeds", async () => {
    const client = seededClient("kb1");
    await runMutation(client, ["review"], true);
    expect(invalidationByKey(client)).toEqual({
      '["reviewSummary","kb1"]': true,
      '["review","kb1","pending",0]': true,
      '["review","kb2"]': false,
      '["ontology","kb1"]': false,
      '["me"]': false,
      '["myKbs","ws1"]': false,
    });
  });

  it("invalidates me and myKbs when session mutation succeeds", async () => {
    const client = seededClient("kb1");
    await runMutation(client, ["session"], true);
    expect(invalidationByKey(client)).toMatchObject({
      '["me"]': true,
      '["myKbs","ws1"]': true,
      '["review","kb1","pending",0]': false,
    });
  });

  it("invalidates nothing when review mutation fails", async () => {
    const client = seededClient("kb1");
    await runMutation(client, ["review"], false);
    expect(Object.values(invalidationByKey(client))).toEqual([false, false, false, false, false, false]);
  });
});

describe("createQueryClient defaults", () => {
  it("sets retry off, refetch on focus and the default stale time, with me never stale", () => {
    const client = createQueryClient(() => undefined);
    expect(client.getDefaultOptions().queries).toMatchObject({
      retry: false,
      refetchOnWindowFocus: true,
      staleTime: DEFAULT_STALE_MS,
    });
    expect(client.getQueryDefaults(["me"]).staleTime).toBe(Infinity);
  });
});

describe("createQueryClient mutation error toast", () => {
  beforeEach(() => vi.mocked(toast.error).mockClear());

  async function runMutationWith(mutationFn: () => Promise<number>, meta?: { errorShown?: boolean }) {
    const client = createQueryClient(() => "kb1");
    await client.getMutationCache().build(client, { mutationFn, meta }).execute(undefined).catch(() => {});
  }

  it("shows one error toast containing Server said no when a mutation without meta rejects with Server said no", async () => {
    await runMutationWith(() => Promise.reject(new Error("Server said no")));
    expect(toast.error).toHaveBeenCalledTimes(1);
    expect(toast.error).toHaveBeenCalledWith(expect.stringContaining("Server said no"));
  });

  it("shows no toast when a failing mutation has errorShown meta", async () => {
    await runMutationWith(() => Promise.reject(new Error("Server said no")), { errorShown: true });
    expect(toast.error).not.toHaveBeenCalled();
  });

  it("shows no toast when a mutation succeeds", async () => {
    await runMutationWith(() => Promise.resolve(1));
    expect(toast.error).not.toHaveBeenCalled();
  });
});
