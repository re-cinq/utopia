import assert from "node:assert/strict";
import test from "node:test";
import { kbRouteEntry, launchPage } from "./support/page-harness.mjs";

const hang = () => new Promise(() => {});
const kbRecord = (id) => ({ id, name: id, workspace_id: "ws", my_role: "owner", visibility: "open", description: "", is_default: false });
const failure = (error) => ({ status: 500, json: { error } });

/** Answers the shell reads every page makes; `handle(route, pathname)` answers the rest and may return a fulfil option, or hang */
async function openPage(t, entry, url, handle) {
  const { page, open } = await launchPage(t, entry);
  await page.route("**/api/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === "/api/v1/auth/me") return route.fulfill({ json: { id: "user", is_admin: true } });
    if (pathname === "/api/v1/workspaces") return route.fulfill({ json: [{ id: "ws", name: "Workspace" }] });
    if (pathname === "/api/v1/workspaces/ws/kbs") return route.fulfill({ json: [kbRecord("one"), kbRecord("two")] });
    if (pathname === "/api/v1/users" || pathname === "/api/v1/users/deactivated") return route.fulfill({ json: [] });
    if (pathname === "/api/v1/kbs/one/readiness" || pathname === "/api/v1/kbs/two/readiness") return route.fulfill({ json: {} });
    if (pathname === "/api/v1/kbs/one") return route.fulfill({ json: kbRecord("one") });
    const reply = await handle(route, pathname);
    return route.fulfill(reply ?? { json: {} }).catch(() => {});
  });
  await open(url);
  return page;
}

const loadingState = (page) => page.locator(".u-skel, [role=status]").first();
const retryButton = (page) => page.getByRole("button", { name: "Retry" });

const chatEntry = kbRouteEntry({ component: "Chat", module: "/src/pages/Chat.tsx", path: "chat" });
const conversationsPath = "/api/v1/kbs/one/conversations";
const chatReplies = (conversations) => (route, pathname) =>
  pathname === conversationsPath ? conversations() : undefined;

test("Chat shows a loading state and no No conversations yet text while the conversations GET hangs", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, chatEntry, "/kb/one/chat", chatReplies(hang));
  await loadingState(page).waitFor();
  assert.equal(await page.getByText("No conversations yet.").count(), 0);
});

test("Chat shows a Retry button and no No conversations yet text when the conversations GET fails with 500", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, chatEntry, "/kb/one/chat", chatReplies(() => failure("Conversations are unavailable")));
  await retryButton(page).waitFor();
  assert.equal(await page.getByText("No conversations yet.").count(), 0);
});

const searchEntry = kbRouteEntry({ component: "Search", module: "/src/pages/Search.tsx", path: "search", searchKeys: ["q"] });
const searchReplies = (results) => (route, pathname) =>
  pathname === "/api/v1/kbs/one/search" ? results() : undefined;

test("Search shows a loading state and no No results found text while the search GET hangs", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, searchEntry, "/kb/one/search?q=alice", searchReplies(hang));
  await page.getByText("Searching…").waitFor();
  assert.equal(await page.getByText("No results found").count(), 0);
});

test("Search shows a Retry search button and no No results found text when the search GET fails with 500", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, searchEntry, "/kb/one/search?q=alice", searchReplies(() => failure("Search is unavailable")));
  await page.getByRole("button", { name: "Retry search" }).waitFor();
  assert.equal(await page.getByText("No results found").count(), 0);
});

const tokensEntry = kbRouteEntry({ component: "Tokens", module: "/src/pages/Tokens.tsx", path: "tokens" });
const tokensReplies = (tokens) => (route, pathname) =>
  pathname === "/api/v1/me/tokens" ? tokens() : undefined;

test("Tokens shows a loading state and no No tokens yet text while the tokens GET hangs", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, tokensEntry, "/kb/one/tokens", tokensReplies(hang));
  await loadingState(page).waitFor();
  assert.equal(await page.getByText("No tokens yet.").count(), 0);
});

test("Tokens shows a Retry button and no No tokens yet text when the tokens GET fails with 500", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, tokensEntry, "/kb/one/tokens", tokensReplies(() => failure("Tokens are unavailable")));
  await retryButton(page).waitFor();
  assert.equal(await page.getByText("No tokens yet.").count(), 0);
});

const reviewEntry = kbRouteEntry({ component: "Review", module: "/src/pages/Review.tsx", path: "review", searchKeys: ["queue", "item"], toasts: true });
const reviewReplies = (summary) => (route, pathname) => {
  if (pathname === "/api/v1/kbs/one/review/summary") return summary();
  if (pathname === "/api/v1/kbs/one/review") return hang();
};

test("Review overview shows a loading state and no Nothing needs attention text while the summary GET hangs", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, reviewEntry, "/kb/one/review", reviewReplies(hang));
  await loadingState(page).waitFor({ state: "attached" });
  assert.equal(await page.getByText("Nothing needs attention").count(), 0);
});

test("Review overview shows a Retry button and no Nothing needs attention text when the summary GET fails with 500", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, reviewEntry, "/kb/one/review", reviewReplies(() => failure("Summary is unavailable")));
  await retryButton(page).waitFor();
  assert.equal(await page.getByText("Nothing needs attention").count(), 0);
});
