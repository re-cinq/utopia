import type { Query } from "@tanstack/react-query";

export type QueryViewState = "error" | "loading" | "empty" | "data";

interface QuerySnapshot<T> {
  isPending: boolean;
  isError: boolean;
  isPlaceholderData: boolean;
  data: T | undefined;
}

export function queryViewState<T>(query: QuerySnapshot<T>, isEmpty: (data: T) => boolean): QueryViewState {
  if (query.data === undefined) return query.isError ? "error" : "loading";
  if (query.isPlaceholderData && isEmpty(query.data)) return "loading";
  if (!query.isPlaceholderData && isEmpty(query.data)) return "empty";
  return "data";
}

export function keepWithinKb<T>(kbId: string, ...scope: string[]) {
  return (previousData: T | undefined, previousQuery: Query<T, Error, T> | undefined): T | undefined =>
    previousQuery && [kbId, ...scope].every((id) => previousQuery.queryKey.includes(id)) ? previousData : undefined;
}
