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
import { Library } from '/src/pages/Library.tsx';
const parent = createRootRoute({ component: Outlet });
const app = createRoute({ getParentRoute: () => parent, id: 'app', component: Outlet });
const kb = createRoute({ getParentRoute: () => app, path: '/kb/$kbId', component: Outlet });
const page = createRoute({ getParentRoute: () => kb, path: 'library',
  validateSearch: (s) => ({ src: typeof s.src === 'string' ? s.src : undefined }), component: Library });
const router = createRouter({ routeTree: parent.addChildren([app.addChildren([kb.addChildren([page])])]) });
const client = new QueryClient({ defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } } });
createRoot(document.getElementById('root')).render(
  React.createElement(QueryClientProvider, { client }, React.createElement(RouterProvider, { router })),
);
`;
const fixture = {
  name: "library-runs-error-fixture",
  enforce: "pre",
  resolveId(id) {
    if (id === "/library-runs-error-entry.js") return "\0library-runs-error-entry";
  },
  load(id) {
    if (id === "\0library-runs-error-entry") return entry;
  },
  configureServer(server) {
    server.middlewares.use(async (req, res, next) => {
      if (!req.url?.startsWith("/kb/")) return next();
      try {
        res.setHeader("content-type", "text/html");
        res.end(await server.transformIndexHtml(req.url,
          '<html><body><div id="root"></div><script type="module" src="/library-runs-error-entry.js"></script></body></html>'));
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

const source = {
  id: "src1", kind: "api", name: "Push feed", config: null, icon: null, sync_interval_minutes: null, sync_cron: null,
  decay: null, last_sync_at: null, last_sync_status: "never", last_sync_error: null, last_sync_added: 0,
  sync_checkpoint: null, doc_count: 0, missing_count: 0, rss_full_content: null,
};

test("Library history shows the Runs are unavailable alert and no noRuns text when the runs GET fails with 500", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, "/kb/one/library?src=src1", async (route, pathname) => {
    if (pathname === "/api/v1/kbs/one/sources") return { json: { sources: [source] } };
    if (pathname === "/api/v1/kbs/one/sources/src1/runs") {
      return { status: 500, json: { error: "Runs are unavailable" } };
    }
  });
  await Promise.all([
    page.waitForResponse((response) => response.url().endsWith("/sources/src1/runs")),
    page.getByRole("button", { name: "History" }).click(),
  ]);
  await page.getByRole("alert").getByText("Runs are unavailable").waitFor();
  assert.equal(await page.getByText("No syncs recorded yet.").count(), 0);
});
