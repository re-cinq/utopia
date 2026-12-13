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
import { KbSettings } from '/src/pages/KbSettings.tsx';
const parent = createRootRoute({ component: Outlet });
const app = createRoute({ getParentRoute: () => parent, id: 'app', component: Outlet });
const kb = createRoute({ getParentRoute: () => app, path: '/kb/$kbId', component: Outlet });
const settings = createRoute({ getParentRoute: () => kb, path: 'settings', component: KbSettings });
const router = createRouter({ routeTree: parent.addChildren([app.addChildren([kb.addChildren([settings])])]) });
const client = new QueryClient({ defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } } });
createRoot(document.getElementById('root')).render(
  React.createElement(QueryClientProvider, { client }, React.createElement(RouterProvider, { router })),
);
`;
const fixture = {
  name: "kb-members-fixture",
  enforce: "pre",
  resolveId(id) {
    if (id === "/kb-members-entry.js") return "\0kb-members-entry";
  },
  load(id) {
    if (id === "\0kb-members-entry") return entry;
  },
  configureServer(server) {
    server.middlewares.use(async (req, res, next) => {
      if (!req.url?.startsWith("/kb/")) return next();
      try {
        res.setHeader("content-type", "text/html");
        res.end(await server.transformIndexHtml(req.url,
          '<html><body><div id="root"></div><script type="module" src="/kb-members-entry.js"></script></body></html>'));
      } catch (error) {
        next(error);
      }
    });
  },
};

const kbDetail = {
  id: "one", workspace_id: "ws", name: "one", kind: "general", description: null,
  visibility: "restricted", is_default: false, auto_extend_ontology: false,
  materialize_inferences: false, auto_type_resolution: false, governance: false,
  governance_since: null, inference_interval_minutes: 60, last_inference_at: null,
  ontology_lang: "en", my_role: "owner",
};
const otherMember = { user_id: "u-2", email: "ada@example.com", display_name: "Ada", role: "editor" };

async function openMembers(t, { membersReply, removeDelayMs = 0 }) {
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
  const deletes = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.route("**/api/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    const method = route.request().method();
    if (pathname === "/api/v1/auth/me") return route.fulfill({ json: { id: "user", is_admin: true } });
    if (pathname === "/api/v1/workspaces") return route.fulfill({ json: [{ id: "ws", name: "Workspace" }] });
    if (pathname === "/api/v1/workspaces/ws/kbs") return route.fulfill({ json: [kbDetail] });
    if (pathname === "/api/v1/kbs/one") return route.fulfill({ json: kbDetail });
    if (pathname === "/api/v1/kbs/one/jobs/failed") return route.fulfill({ json: { failed: 0 } });
    if (pathname === "/api/v1/users") return route.fulfill({ json: [] });
    if (pathname === "/api/v1/kbs/one/members" && method === "GET") return membersReply(route);
    if (method === "DELETE" && pathname.startsWith("/api/v1/kbs/one/members/")) {
      deletes.push({ method, pathname });
      if (removeDelayMs) await new Promise((resolve) => setTimeout(resolve, removeDelayMs));
      return route.fulfill({ json: { ok: true } });
    }
    return route.fulfill({ status: 404, json: { error: `unexpected ${method} ${pathname}` } });
  });
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/kb/one/settings`);
  await page.getByRole("button", { name: "Members", exact: true }).click();
  return { page, errors, deletes };
}

test("Members section shows Members are unavailable in an alert when the members GET fails with 500", { timeout: 45_000 }, async (t) => {
  const { page } = await openMembers(t, {
    membersReply: (route) => route.fulfill({ status: 500, json: { error: "Members are unavailable" } }),
  });
  await page.getByRole("alert").getByText("Members are unavailable").waitFor();
});

test("Members section shows a loading status and no empty text while the members GET is delayed 3s", { timeout: 45_000 }, async (t) => {
  const { page } = await openMembers(t, {
    membersReply: async (route) => {
      await new Promise((resolve) => setTimeout(resolve, 3_000));
      return route.fulfill({ json: { members: [] } }).catch(() => {});
    },
  });
  await page.getByRole("status").waitFor();
  assert.equal(await page.getByText("No per-KB roles set.").count(), 0);
});

test("Members records one DELETE for Ada when Remove is double-clicked while the removal is pending", { timeout: 45_000 }, async (t) => {
  const { page, errors, deletes } = await openMembers(t, {
    membersReply: (route) => route.fulfill({ json: { members: [otherMember] } }),
    removeDelayMs: 1_500,
  });
  await page.getByText("ada@example.com").waitFor();
  await Promise.all([
    page.waitForResponse((response) => response.request().method() === "DELETE"),
    page.getByRole("button", { name: "Remove", exact: true }).dblclick(),
  ]);
  assert.equal(deletes.length, 1);
  assert.deepEqual(errors, []);
});
