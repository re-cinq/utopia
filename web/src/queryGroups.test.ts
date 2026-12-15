import { describe, expect, it } from "vitest";
import { keysFor } from "./queryGroups";

describe("keysFor", () => {
  it("lists the five review heads scoped to kb1 for the review domain", () => {
    expect(keysFor(["review"], "kb1")).toEqual([
      ["review", "kb1"],
      ["reviewSummary", "kb1"],
      ["reviewHistory", "kb1"],
      ["mappings", "kb1"],
      ["ontologyRegressions", "kb1"],
    ]);
  });

  it("lists readiness once for graph and document, keeping docId-keyed heads head-only", () => {
    expect(keysFor(["graph", "document"], "kb1")).toEqual([
      ["graph", "kb1"],
      ["entity", "kb1"],
      ["entitySearch", "kb1"],
      ["entityHistory", "kb1"],
      ["type-entities", "kb1"],
      ["ontology", "kb1"],
      ["kbOne", "kb1"],
      ["readiness", "kb1"],
      ["rules", "kb1"],
      ["uniqueness", "kb1"],
      ["documents", "kb1"],
      ["docCount", "kb1"],
      ["docDetail"],
      ["docExtractions"],
      ["extraction-drops", "kb1"],
      ["sourceRuns", "kb1"],
    ]);
  });

  it("gives head-only keys for session except kbOne scoped to kb1", () => {
    expect(keysFor(["session"], "kb1")).toEqual([
      ["me"],
      ["workspaceRole"],
      ["kbOne", "kb1"],
      ["kbs"],
      ["myKbs"],
      ["orgUsers"],
    ]);
  });

  it("gives head-only alerts and jobs for the alert domain", () => {
    expect(keysFor(["alert"], "kb1")).toEqual([["alerts"], ["jobs"]]);
  });
});
