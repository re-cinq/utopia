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
import { RulesPanel } from '/src/pages/RulesPanel.tsx';
const Host = () => React.createElement(RulesPanel, { kbId: 'one', classes: [], attributes: [], relations: [], onError: () => {} });
const client = new QueryClient({ defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } } });
createRoot(document.getElementById('root')).render(
  React.createElement(QueryClientProvider, { client }, React.createElement(Host)),
);
`;
const fixture = {
  name: "rules-toggle-fixture",
  enforce: "pre",
  resolveId(id) {
    if (id === "/rules-toggle-entry.js") return "\0rules-toggle-entry";
  },
  load(id) {
    if (id === "\0rules-toggle-entry") return entry;
  },
  configureServer(server) {
    server.middlewares.use(async (req, res, next) => {
      if (!req.url?.startsWith("/host/")) return next();
      try {
        res.setHeader("content-type", "text/html");
        res.end(await server.transformIndexHtml(req.url,
          '<html><body><div id="root"></div><script type="module" src="/rules-toggle-entry.js"></script></body></html>'));
      } catch (error) {
        next(error);
      }
    });
  },
};

const rule = {
  id: "rule-1", name: "Veteran rule", subject_type_id: "t1", subject_label: "Person", conclusion: "typing",
  conclude_type_id: "t2", conclude_type_label: "Veteran", conclude_predicate_label: null,
  conditions: [], enabled: true, derived_count: 0, capped: 0, version: 1,
};
const updateDelayMs = 1_500;

test("Rule toggle sends one update for Veteran rule when double-clicked while the update is pending", { timeout: 45_000 }, async (t) => {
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
  const updates = [];
  await page.route("**/api/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    const method = route.request().method();
    if (pathname === "/api/v1/kbs/one/rules" && method === "GET") return route.fulfill({ json: { rules: [rule] } });
    if (pathname === "/api/v1/kbs/one/rules/rule-1" && method !== "GET") {
      updates.push({ method, body: route.request().postDataJSON() });
      await new Promise((resolve) => setTimeout(resolve, updateDelayMs));
      return route.fulfill({ json: { ok: true } }).catch(() => {});
    }
    return route.fulfill({ json: {} });
  });
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/host/rules`);
  const toggle = page.getByRole("button", { name: "On", exact: true });
  await toggle.waitFor();
  await Promise.all([
    page.waitForResponse((response) => response.url().endsWith("/rules/rule-1") && response.request().method() !== "GET"),
    toggle.dblclick(),
  ]);
  assert.equal(updates.length, 1);
});
