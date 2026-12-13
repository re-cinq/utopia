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
  name: "kb-glossary-fixture",
  enforce: "pre",
  resolveId(id) {
    if (id === "/kb-glossary-entry.js") return "\0kb-glossary-entry";
  },
  load(id) {
    if (id === "\0kb-glossary-entry") return entry;
  },
  configureServer(server) {
    server.middlewares.use(async (req, res, next) => {
      if (!req.url?.startsWith("/kb/")) return next();
      try {
        res.setHeader("content-type", "text/html");
        res.end(await server.transformIndexHtml(req.url,
          '<html><body><div id="root"></div><script type="module" src="/kb-glossary-entry.js"></script></body></html>'));
      } catch (error) {
        next(error);
      }
    });
  },
};

const kbDetail = {
  id: "one", workspace_id: "ws", name: "one", kind: "general", description: null,
  visibility: "open", is_default: false, auto_extend_ontology: false,
  materialize_inferences: false, auto_type_resolution: false, governance: false,
  governance_since: null, inference_interval_minutes: 60, last_inference_at: null,
  ontology_lang: "en", my_role: "owner",
};

async function openGlossary(t, entries, { saveRefusal, saveDelayMs = 0 } = {}) {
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
  const saves = [];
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
    if (pathname === "/api/v1/kbs/one/glossary" && method === "GET") return route.fulfill({ json: entries });
    if (pathname === "/api/v1/kbs/one/glossary" && method === "PUT") {
      const body = route.request().postDataJSON();
      saves.push({ method, pathname, body });
      if (saveDelayMs) await new Promise((resolve) => setTimeout(resolve, saveDelayMs));
      if (saveRefusal) return route.fulfill({ status: 422, json: saveRefusal });
      return route.fulfill({ json: { id: "entry-1", ...body } });
    }
    if (method === "DELETE" && pathname.startsWith("/api/v1/kbs/one/glossary/")) {
      deletes.push({ method, pathname });
      return route.fulfill({ json: { ok: true } });
    }
    return route.fulfill({ status: 404, json: { error: `unexpected ${method} ${pathname}` } });
  });
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/kb/one/settings`);
  return { page, errors, saves, deletes };
}

test("Glossary tab sends one PUT with heard_as Laura and Lord when Lore is saved", { timeout: 45_000 }, async (t) => {
  const { page, errors, saves } = await openGlossary(t, []);
  await page.getByRole("button", { name: "Glossary", exact: true }).click();
  await page.getByRole("textbox", { name: "Term", exact: true }).fill("Lore");
  await page.getByRole("textbox", { name: "What it is", exact: true }).fill("re-cinq's software factory platform");
  await page.getByRole("textbox", { name: "Heard as", exact: true }).fill("Laura, Lord");
  await Promise.all([
    page.waitForRequest((request) => request.method() === "PUT"),
    page.getByRole("button", { name: "Save", exact: true }).click(),
  ]);
  assert.deepEqual(saves, [
    {
      method: "PUT",
      pathname: "/api/v1/kbs/one/glossary",
      body: { term: "Lore", note: "re-cinq's software factory platform", heard_as: ["Laura", "Lord"] },
    },
  ]);
  assert.deepEqual(errors, []);
});

test("Glossary row Lore sends one DELETE for g-1 when removal is confirmed", { timeout: 45_000 }, async (t) => {
  const lore = { id: "g-1", term: "Lore", note: "re-cinq's software factory platform", heard_as: ["Laura", "Lord"] };
  const { page, errors, deletes } = await openGlossary(t, [lore]);
  await page.getByRole("button", { name: "Glossary", exact: true }).click();
  await page.getByText("Laura, Lord").waitFor();
  await page.getByRole("button", { name: "Remove Lore" }).click();
  await Promise.all([
    page.waitForRequest((request) => request.method() === "DELETE"),
    page.waitForResponse((response) => response.request().method() === "DELETE"),
    page.getByRole("button", { name: "Remove", exact: true }).click(),
  ]);
  assert.equal(await page.getByRole("alert").count(), 0);
  assert.deepEqual(deletes, [{ method: "DELETE", pathname: "/api/v1/kbs/one/glossary/g-1" }]);
  assert.deepEqual(errors, []);
});

test("Glossary shows the server's blank-note refusal and keeps Lore in Term when the note is spaces", { timeout: 45_000 }, async (t) => {
  const message = "A glossary entry needs a note saying what the term is";
  const { page } = await openGlossary(t, [], { saveRefusal: { error: message, code: "glossary_note_blank" } });
  await page.getByRole("button", { name: "Glossary", exact: true }).click();
  await page.getByRole("textbox", { name: "Term", exact: true }).fill("Lore");
  await page.getByRole("textbox", { name: "What it is", exact: true }).fill("   ");
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await page.getByRole("alert").getByText(message).waitFor();
  assert.equal(await page.getByRole("textbox", { name: "Term", exact: true }).inputValue(), "Lore");
});

test("Glossary records one PUT for Lore when Save is double-clicked while the save is pending", { timeout: 45_000 }, async (t) => {
  const { page, errors, saves } = await openGlossary(t, [], { saveDelayMs: 500 });
  await page.getByRole("button", { name: "Glossary", exact: true }).click();
  await page.getByRole("textbox", { name: "Term", exact: true }).fill("Lore");
  await page.getByRole("textbox", { name: "What it is", exact: true }).fill("re-cinq's software factory platform");
  await page.getByRole("textbox", { name: "Heard as", exact: true }).fill("Laura");
  await Promise.all([
    page.waitForResponse((response) => response.request().method() === "PUT"),
    page.getByRole("button", { name: "Save", exact: true }).dblclick(),
  ]);
  assert.equal(saves.length, 1);
  assert.deepEqual(errors, []);
});
