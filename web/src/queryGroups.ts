import type { QueryKey } from "@tanstack/react-query";

/** The one table of which cached reads a change of each kind touches (shared by the event stream, kb switching and mutations). */
export type Domain = "graph" | "document" | "review" | "pending" | "ontology_proposals" | "source" | "alert" | "session";

export const QUERY_GROUPS: Record<Domain, readonly string[]> = {
  graph: ["graph", "entity", "entitySearch", "entityHistory", "type-entities", "ontology", "kbOne", "readiness", "rules", "uniqueness"],
  document: ["documents", "docCount", "docDetail", "docExtractions", "extraction-drops", "sourceRuns", "readiness"],
  review: ["review", "reviewSummary", "reviewHistory", "mappings", "ontologyRegressions"],
  pending: ["pending", "review", "reviewSummary"],
  ontology_proposals: ["storedProposals", "questions", "questionReport"],
  source: ["sources", "documents", "sourceRuns", "docCount", "kbDataSources"],
  alert: ["alerts", "jobs"],
  session: ["me", "workspaceRole", "kbOne", "kbs", "myKbs", "orgUsers"],
};

export const KB_DOMAINS: readonly Domain[] = (Object.keys(QUERY_GROUPS) as Domain[]).filter((domain) => domain !== "session");

const HEAD_ONLY: ReadonlySet<string> = new Set([
  "docDetail",
  "docExtractions",
  "me",
  "workspaceRole",
  "kbs",
  "myKbs",
  "orgUsers",
  "alerts",
  "jobs",
]);

export function keysFor(domains: readonly Domain[], kbId: string): QueryKey[] {
  const heads = new Set(domains.flatMap((domain) => QUERY_GROUPS[domain]));
  return [...heads].map((head) => (HEAD_ONLY.has(head) ? [head] : [head, kbId]));
}
