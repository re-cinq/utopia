import type { ReactNode } from "react";
import type { UseQueryResult } from "@tanstack/react-query";
import { S } from "../i18n";
import { Button, ErrorText } from "./index";
import { queryViewState } from "./queryViewState";

interface QueryViewProps<T> {
  query: UseQueryResult<T>;
  loading: ReactNode;
  empty?: ReactNode;
  isEmpty?: (data: T) => boolean;
  children: (data: T) => ReactNode;
}

export function QueryError({ onRetry }: { onRetry: () => void }) {
  return (
    <div className="flex items-center gap-3">
      <ErrorText>{S.queryView.loadError}</ErrorText>
      <Button onClick={onRetry}>{S.queryView.retry}</Button>
    </div>
  );
}

export function QueryView<T>({ query, loading, empty, isEmpty, children }: QueryViewProps<T>) {
  const state = queryViewState(query, isEmpty ?? (() => false));
  if (state === "error") return <QueryError onRetry={() => void query.refetch()} />;
  if (state === "loading") return loading;
  if (state === "empty") return empty ?? null;
  return children(query.data as T);
}
