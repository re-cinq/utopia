import { MutationCache, QueryClient } from "@tanstack/react-query";
import { DEFAULT_STALE_MS, applyQueryDefaults } from "./queryDefaults";
import { keysFor, type Domain } from "./queryGroups";

declare module "@tanstack/react-query" {
  interface Register {
    mutationMeta: { invalidates?: readonly Domain[] };
  }
}

export function invalidateDomains(client: QueryClient, domains: readonly Domain[], kbId: string): Promise<void[]> {
  return Promise.all(keysFor(domains, kbId).map((queryKey) => client.invalidateQueries({ queryKey })));
}

/** Builds the app's QueryClient; a successful mutation invalidates the cached reads of the domains named in its meta. */
export function createQueryClient(currentKbId: () => string | undefined): QueryClient {
  const client: QueryClient = new QueryClient({
    defaultOptions: {
      queries: { retry: false, refetchOnWindowFocus: true, staleTime: DEFAULT_STALE_MS },
    },
    mutationCache: new MutationCache({
      onSuccess: (_data, _variables, _context, mutation) => {
        const domains = mutation.options.meta?.invalidates;
        if (!domains) return;
        return invalidateDomains(client, domains, currentKbId() ?? "");
      },
    }),
  });
  applyQueryDefaults(client);
  return client;
}
