import { MutationCache, QueryClient } from "@tanstack/react-query";
import { DEFAULT_STALE_MS, applyQueryDefaults } from "./queryDefaults";
import { keysFor, type Domain } from "./queryGroups";
import { toast } from "./ui/toast";

declare module "@tanstack/react-query" {
  interface Register {
    mutationMeta: { invalidates?: readonly Domain[]; errorShown?: boolean };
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
      onError: (error, _variables, _context, mutation) => {
        if (mutation.options.meta?.errorShown) return;
        toast.error(error instanceof Error ? error.message : String(error));
      },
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
