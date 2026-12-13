import { createElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it, vi } from "vitest";
import { S } from "../i18n";
import { EntityHistory } from "./EntityHistory";

const history = vi.hoisted(() => ({
  error: new Error("History request failed"),
  refetch: vi.fn(),
  retry: undefined as (() => void) | undefined,
  data: undefined as unknown,
}));

vi.mock("@tanstack/react-query", async (importOriginal) => ({
  ...await importOriginal<typeof import("@tanstack/react-query")>(),
  useQuery: () => ({ isError: true, error: history.error, refetch: history.refetch, data: history.data }),
}));
vi.mock("../kb", async (importOriginal) => ({
  ...await importOriginal<typeof import("../kb")>(),
  useKbId: () => "kb",
}));
vi.mock("../ui", async (importOriginal) => ({
  ...await importOriginal<typeof import("../ui")>(),
  LinkButton: ({ onClick, children }: { onClick: () => void; children: ReactNode }) => {
    history.retry = onClick;
    return createElement("button", null, children);
  },
}));

it("shows a history load failure and lets the reader retry", () => {
  const markup = renderToStaticMarkup(createElement(EntityHistory, { kbId: "kb", entityId: "entity" }));
  expect(markup).toContain(history.error.message);
  expect(markup).not.toContain(S.graph.historyEmpty);
  expect(markup).toContain(S.ask.retryHistory);

  history.retry?.();
  expect(history.refetch).toHaveBeenCalledOnce();
});

it("shows Alice's event and not the error when the query has data and also an error", () => {
  history.data = { total: 1, events: [{
    fact_id: "fact-1", at: "2026-12-01T00:00:00Z", kind: "asserted", direction: "out", predicate_label: "works at",
    other_name: "Acme", object_value: null, valid_from: null, valid_to: null, valid_from_precision: null,
    valid_to_precision: null, confidence: 0.9, actor_name: "Alice", action: null, document_id: null,
    filename: null, quote: null, from_type_label: null, to_type_label: null,
  }] };
  const markup = renderToStaticMarkup(createElement(EntityHistory, { kbId: "kb", entityId: "entity" }));
  history.data = undefined;
  expect(markup).toContain("Alice");
  expect(markup).not.toContain(history.error.message);
});
