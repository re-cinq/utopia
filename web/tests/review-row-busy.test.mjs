import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { createServer } from "vite";

// Run with the optional Chromium setup used by chat-pagination.test.mjs.
const require = createRequire(import.meta.url);
const { chromium } = require(process.env.CHAT_PLAYWRIGHT_PATH || "playwright-core");
const root = fileURLToPath(new URL("../", import.meta.url));
const entry = `
import React from 'react';
import { createRoot } from 'react-dom/client';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { createRouter, createRootRoute, createRoute, RouterProvider, Outlet } from '@tanstack/react-router';
import { Review } from '/src/pages/Review.tsx';
const parent = createRootRoute({ component: Outlet });
const app = createRoute({ getParentRoute: () => parent, id: 'app', component: Outlet });
const kb = createRoute({ getParentRoute: () => app, path: '/kb/$kbId', component: Outlet });
const review = createRoute({ getParentRoute: () => kb, path: 'review',
  validateSearch: (s) => ({ queue: typeof s.queue === 'string' ? s.queue : undefined,
    item: typeof s.item === 'string' ? s.item : undefined }), component: Review });
const router = createRouter({ routeTree: parent.addChildren([app.addChildren([kb.addChildren([review])])]) });
const client = new QueryClient({ defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } } });
createRoot(document.getElementById('root')).render(
  React.createElement(QueryClientProvider, { client }, React.createElement(RouterProvider, { router })),
);
`;
const fixture = {
  name: "review-row-busy-fixture",
  enforce: "pre",
  resolveId(id) {
    if (id === "/review-ui-entry.js") return "\0review-ui-entry";
  },
  load(id) {
    if (id === "\0review-ui-entry") return entry;
  },
  configureServer(server) {
    server.middlewares.use(async (req, res, next) => {
      if (!req.url?.startsWith("/kb/")) return next();
      try {
        res.setHeader("content-type", "text/html");
        res.end(await server.transformIndexHtml(req.url,
          '<html><body><div id="root"></div><script type="module" src="/review-ui-entry.js"></script></body></html>'));
      } catch (error) {
        next(error);
      }
    });
  },
};

const counts = {
  pending: 0, duplicates: 0, duplicates_same_type: 0, duplicates_type_conflict: 0, conflicts: 2,
  unconfirmed: 0, lowconf: 0, mappings: 0, violations: 0, defects: 0, alignment: 0, errata: 0,
  merges: 0, agent: 0, agent_rows: 0, agent_running: false, agent_queue: 0,
};
const conflictOf = (id, subject) => ({
  id,
  reason: "simultaneous",
  created_at: "2026-12-01T00:00:00Z",
  predicate_label: "works at",
  old_fact_id: `${id}-old`,
  old_subject: subject,
  old_object: "Acme",
  old_valid_from: null,
  old_valid_from_precision: null,
  new_fact_id: `${id}-new`,
  new_subject: subject,
  new_object: "Globex",
  new_valid_from: "2026-01-01T00:00:00Z",
  new_valid_from_precision: "day",
  new_confidence: 0.8,
});
const conflicts = [conflictOf("conflict-1", "Alice"), conflictOf("conflict-2", "Bob")];
const actionDelayMs = 1_500;

async function openConflicts(t) {
  const server = await createServer({
    root, configFile: false, plugins: [fixture],
    resolve: { alias: { "@": `${root}src` } }, esbuild: { jsx: "automatic" },
    optimizeDeps: { include: ["react/jsx-dev-runtime"] },
    server: { host: "127.0.0.1", port: 0, hmr: false },
  });
  await server.listen();
  t.after(() => server.close());
  const browser = await chromium.launch({ executablePath: process.env.CHAT_CHROMIUM_PATH || undefined, headless: true });
  t.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(8_000);
  const errors = [];
  const actions = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.route("**/api/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === "/api/v1/auth/me") return route.fulfill({ json: { id: "user", is_admin: true } });
    if (pathname === "/api/v1/workspaces") return route.fulfill({ json: [{ id: "ws", name: "Workspace" }] });
    if (pathname === "/api/v1/workspaces/ws/kbs") return route.fulfill({ json: [
      { id: "one", name: "one", workspace_id: "ws", my_role: "owner" },
    ] });
    if (pathname === "/api/v1/kbs/one") return route.fulfill({ json: { id: "one", name: "one", workspace_id: "ws", my_role: "owner" } });
    if (pathname === "/api/v1/kbs/one/readiness") return route.fulfill({ json: {} });
    if (route.request().method() === "POST" && pathname.startsWith("/api/v1/kbs/one/conflicts/")) {
      actions.push({ pathname, body: route.request().postDataJSON() });
      await new Promise((resolve) => setTimeout(resolve, actionDelayMs));
      return route.fulfill({ json: { ok: true } });
    }
    if (pathname === "/api/v1/kbs/one/review") {
      return route.fulfill({ json: { counts, queue: "conflicts", items: conflicts } });
    }
    return route.fulfill({ json: {} });
  });
  const url = `http://127.0.0.1:${server.httpServer.address().port}/kb/one/review?queue=conflicts`;
  await page.goto(url);
  return { page, errors, actions };
}

test("Conflict row conflict-1 stays disabled and acted on once when conflict-2 is kept while conflict-1 is still pending", { timeout: 45_000 }, async (t) => {
  const { page, errors, actions } = await openConflicts(t);
  const rowOf = (subject) => page.locator("div.glass").filter({ hasText: subject })
    .filter({ has: page.getByRole("button", { name: "Keep both", exact: true }) }).last();
  const alice = rowOf("Alice");
  const bob = rowOf("Bob");
  await bob.waitFor();
  const actedOn = (id) => page.waitForResponse((response) =>
    response.request().method() === "POST" && response.url().endsWith(`/conflicts/${id}`));
  const responses = Promise.all([actedOn("conflict-1"), actedOn("conflict-2")]);
  await alice.getByRole("button", { name: "Keep both", exact: true }).click();
  await bob.getByRole("button", { name: "Keep both", exact: true }).click();
  await page.waitForFunction(() => [...document.querySelectorAll("button")]
    .some((button) => button.textContent.trim() === "Keep both" && button.disabled));
  await page.waitForTimeout(200);
  assert.deepEqual(
    [
      await alice.getByRole("button", { name: "Keep both", exact: true }).isDisabled(),
      await alice.getByRole("button", { name: "Reject new", exact: true }).isDisabled(),
    ],
    [true, true],
  );
  await responses;
  assert.deepEqual(actions.map((action) => action.pathname).sort(), [
    "/api/v1/kbs/one/conflicts/conflict-1",
    "/api/v1/kbs/one/conflicts/conflict-2",
  ]);
  assert.deepEqual(errors, []);
});
