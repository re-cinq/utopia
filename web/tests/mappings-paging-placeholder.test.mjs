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
import { Mappings } from '/src/pages/Mappings.tsx';
const parent = createRootRoute({ component: Outlet });
const app = createRoute({ getParentRoute: () => parent, id: 'app', component: Outlet });
const kb = createRoute({ getParentRoute: () => app, path: '/kb/$kbId', component: Outlet });
const page = createRoute({ getParentRoute: () => kb, path: 'mappings',
  validateSearch: (s) => ({ src: typeof s.src === 'string' ? s.src : undefined }), component: Mappings });
const router = createRouter({ routeTree: parent.addChildren([app.addChildren([kb.addChildren([page])])]) });
const client = new QueryClient({ defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } } });
createRoot(document.getElementById('root')).render(
  React.createElement(QueryClientProvider, { client }, React.createElement(RouterProvider, { router })),
);
`;
const fixture = {
  name: "mappings-paging-fixture",
  enforce: "pre",
  resolveId(id) {
    if (id === "/mappings-paging-entry.js") return "\0mappings-paging-entry";
  },
  load(id) {
    if (id === "\0mappings-paging-entry") return entry;
  },
  configureServer(server) {
    server.middlewares.use(async (req, res, next) => {
      if (!req.url?.startsWith("/kb/")) return next();
      try {
        res.setHeader("content-type", "text/html");
        res.end(await server.transformIndexHtml(req.url,
          '<html><body><div id="root"></div><script type="module" src="/mappings-paging-entry.js"></script></body></html>'));
      } catch (error) {
        next(error);
      }
    });
  },
};

const kbRecord = { id: "one", name: "one", workspace_id: "ws", my_role: "owner", visibility: "open", description: "", is_default: false };

async function openPage(t, url, handle) {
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
  await page.route("**/api/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === "/api/v1/auth/me") return route.fulfill({ json: { id: "user", is_admin: true } });
    if (pathname === "/api/v1/workspaces") return route.fulfill({ json: [{ id: "ws", name: "Workspace" }] });
    if (pathname === "/api/v1/workspaces/ws/kbs") return route.fulfill({ json: [kbRecord] });
    if (pathname === "/api/v1/kbs/one") return route.fulfill({ json: kbRecord });
    if (pathname === "/api/v1/kbs/one/readiness") return route.fulfill({ json: {} });
    const reply = await handle(route, pathname);
    return route.fulfill(reply ?? { json: {} }).catch(() => {});
  });
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}${url}`);
  return page;
}

const concept = {
  id: "m1", concept_id: "c1", concept_name: "Revenue", source: "warehouse", table_name: "sales", expr: "sum(amount)",
  sql: null, unit: null, summary: null, derived: false, status: "proposed",
};
const counts = { proposed: 1, confirmed: 0, rejected: 0 };
const nextPageDelayMs = 1_500;

test("Mappings keeps the Revenue row and shows no Loading status while the searched page is pending", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, "/kb/one/mappings", async (route, pathname) => {
    if (pathname !== "/api/v1/kbs/one/mappings") return;
    const search = new URL(route.request().url()).searchParams.get("q");
    if (search) await new Promise((resolve) => setTimeout(resolve, nextPageDelayMs));
    return { json: { items: search ? [] : [concept], total: search ? 0 : 1, counts, last_run: null } };
  });
  const row = page.getByText("Revenue", { exact: true });
  await row.waitFor();
  await Promise.all([
    page.waitForRequest((request) => new URL(request.url()).searchParams.get("q") === "zzz"),
    page.getByPlaceholder("Search concept, source or table…").fill("zzz"),
  ]);
  assert.equal(await row.count(), 1);
  assert.equal(await page.getByRole("status").getByText("Loading…").count(), 0);
});
