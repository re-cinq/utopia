// Boot code shared by the page tests that render one page in Chromium against a vite dev server.
// Run with the optional Chromium setup used by chat-pagination.test.mjs (CHAT_PLAYWRIGHT_PATH, CHAT_CHROMIUM_PATH).
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { createServer } from "vite";

const require = createRequire(import.meta.url);
const { chromium } = require(process.env.CHAT_PLAYWRIGHT_PATH || "playwright-core");
const root = fileURLToPath(new URL("../../", import.meta.url));
const entryId = "/page-entry.js";
const servedPrefixes = ["/kb/", "/host/"];

/** Entry module that renders `element` inside a QueryClientProvider; `imports` and `setup` are the test's own lines */
export const providerEntry = ({ imports, setup = "", element }) => `
import React from 'react';
import { createRoot } from 'react-dom/client';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
${imports}
${setup}
const client = new QueryClient({ defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } } });
createRoot(document.getElementById('root')).render(
  React.createElement(QueryClientProvider, { client }, ${element}),
);
`;

/** Entry module that mounts `component` (exported by `module`) at /kb/$kbId/`path`; `searchKeys` are the string search params the route reads.
    `toasts` also mounts the app's ToastHost, for pages that report failures as toasts */
export const kbRouteEntry = ({ component, module, path, searchKeys = [], toasts = false }) => providerEntry({
  imports: `import { createRouter, createRootRoute, createRoute, RouterProvider, Outlet } from '@tanstack/react-router';
import { ${component} } from '${module}';${toasts ? "\nimport { ToastHost } from '/src/toast.tsx';" : ""}`,
  setup: `const parent = createRootRoute({ component: Outlet });
const app = createRoute({ getParentRoute: () => parent, id: 'app', component: Outlet });
const kb = createRoute({ getParentRoute: () => app, path: '/kb/$kbId', component: Outlet });
const page = createRoute({ getParentRoute: () => kb, path: '${path}',
  validateSearch: (s) => ({ ${searchKeys.map((key) => `${key}: typeof s.${key} === 'string' ? s.${key} : undefined`).join(", ")} }), component: ${component} });
const router = createRouter({ routeTree: parent.addChildren([app.addChildren([kb.addChildren([page])])]) });`,
  element: toasts
    ? "React.createElement(React.Fragment, null, React.createElement(RouterProvider, { router }), React.createElement(ToastHost))"
    : "React.createElement(RouterProvider, { router })",
});

const entryPlugin = (entry) => ({
  name: "page-harness-entry",
  enforce: "pre",
  resolveId(id) {
    if (id === entryId) return `\0${entryId}`;
  },
  load(id) {
    if (id === `\0${entryId}`) return entry;
  },
  configureServer(server) {
    server.middlewares.use(async (req, res, next) => {
      if (!servedPrefixes.some((prefix) => req.url?.startsWith(prefix))) return next();
      try {
        res.setHeader("content-type", "text/html");
        res.end(await server.transformIndexHtml(req.url,
          `<html><body><div id="root"></div><script type="module" src="${entryId}"></script></body></html>`));
      } catch (error) {
        next(error);
      }
    });
  },
});

/** Starts vite and Chromium for `entry`, closing both after the test `t`. Register `page.route` handlers first, then `open(path)` */
export async function launchPage(t, entry) {
  const server = await createServer({
    root, configFile: false, plugins: [entryPlugin(entry)],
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
  const open = (path) => page.goto(`http://127.0.0.1:${server.httpServer.address().port}${path}`);
  return { page, open };
}
