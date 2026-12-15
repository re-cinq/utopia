import { describe, expect, it } from "vitest";
import { keepWithinKb, queryViewState } from "./queryViewState";

const isEmpty = (items: string[]) => items.length === 0;

const settled = { isPending: false, isError: false, isPlaceholderData: false };

describe("queryViewState", () => {
  it.each([
    ["error when failed with no data", { ...settled, isError: true, data: undefined }, "error"],
    ["data when a refetch failed but earlier items remain", { ...settled, isError: true, data: ["a"] }, "data"],
    ["loading when pending with no data", { ...settled, isPending: true, data: undefined }, "loading"],
    ["loading when placeholder is empty", { ...settled, isPlaceholderData: true, data: [] }, "loading"],
    ["data when placeholder has items", { ...settled, isPlaceholderData: true, data: ["a"] }, "data"],
    ["empty when succeeded with no items", { ...settled, data: [] }, "empty"],
    ["data when succeeded with items", { ...settled, data: ["a"] }, "data"],
  ] as const)("returns %s", (_name, query, expected) => {
    expect(queryViewState({ ...query, data: query.data as string[] | undefined }, isEmpty)).toEqual(expected);
  });
});

describe("keepWithinKb", () => {
  const previousItems = ["a"];

  it("returns previous data when previous query was for the same kb", () => {
    const placeholder = keepWithinKb("kb-1");
    expect(placeholder(previousItems, { queryKey: ["chats", "kb-1"] } as never)).toEqual(previousItems);
  });

  it("returns undefined when previous query was for another kb", () => {
    const placeholder = keepWithinKb("kb-1");
    expect(placeholder(previousItems, { queryKey: ["chats", "kb-2"] } as never)).toEqual(undefined);
  });

  it("returns undefined when previous query was for another entity in the same kb", () => {
    const placeholder = keepWithinKb("kb-1", "entity-2");
    expect(placeholder(previousItems, { queryKey: ["entityHistory", "kb-1", "entity-1", 0] } as never)).toEqual(undefined);
  });

  it("returns previous data when previous query was another page of the same entity", () => {
    const placeholder = keepWithinKb("kb-1", "entity-1");
    expect(placeholder(previousItems, { queryKey: ["entityHistory", "kb-1", "entity-1", 0] } as never)).toEqual(previousItems);
  });

  it("returns undefined when there is no previous query", () => {
    const placeholder = keepWithinKb("kb-1");
    expect(placeholder(previousItems, undefined)).toEqual(undefined);
  });
});
