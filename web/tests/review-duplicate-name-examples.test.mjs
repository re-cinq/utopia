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
import { docSearch } from '/src/quotes.ts';
import { ToastHost } from '/src/toast.tsx';
const parent = createRootRoute({ component: Outlet });
const app = createRoute({ getParentRoute: () => parent, id: 'app', component: Outlet });
const kb = createRoute({ getParentRoute: () => app, path: '/kb/$kbId', component: Outlet });
const review = createRoute({ getParentRoute: () => kb, path: 'review',
  validateSearch: (s) => ({ queue: typeof s.queue === 'string' ? s.queue : undefined,
    item: typeof s.item === 'string' ? s.item : undefined }), component: Review });
const doc = createRoute({ getParentRoute: () => kb, path: 'doc/$docId',
  validateSearch: docSearch, component: () => null });
const router = createRouter({ routeTree: parent.addChildren([app.addChildren([kb.addChildren([review, doc])])]) });
const client = new QueryClient({ defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } } });
createRoot(document.getElementById('root')).render(
  React.createElement(QueryClientProvider, { client }, React.createElement(RouterProvider, { router }), React.createElement(ToastHost)),
);
`;
const fixture = {
  name: "review-ui-fixture",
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
  pending: 0, duplicates: 1, duplicates_same_type: 1, duplicates_type_conflict: 0, conflicts: 0,
  unconfirmed: 0, lowconf: 0, mappings: 0, violations: 0, defects: 0, alignment: 0, errata: 0,
  merges: 0, agent: 0, agent_rows: 0, agent_running: false, agent_queue: 0,
};
const lauraExample = {
  quote: "Bogdan Szabo: I will look at what's missing from Laura so we can do another release.",
  filename: "Agentic PDLC & Factory – Daily 2.vtt",
  document_id: "doc-daily-2",
  chunk_id: "chunk-17",
};
const side = (id, name, names) => ({
  id, name, type_label: "Project", color: "#4f46e5", disambiguator: null, degree: 4, top_facts: [], names,
});
const duplicate = {
  id: "pair-1",
  score: 0.91,
  reason: null,
  stage: "human",
  created_at: "2026-12-01T00:00:00Z",
  proposal: null,
  left: side("lore", "Lore", [
    { fact_id: "f-lore", name: "Lore", primary: true, example: null },
    { fact_id: "f-laura", name: "Laura", primary: false, example: lauraExample },
    {
      fact_id: "f-law", name: "law", primary: false,
      example: {
        quote: "Alice Example: The law pipeline needs one more review before we ship.",
        filename: "Planning – Weekly 3.vtt",
        document_id: "doc-weekly-3",
        chunk_id: "chunk-5",
      },
    },
  ]),
  right: side("lore-project", "Lore project", [
    { fact_id: "f-lore-project", name: "Lore project", primary: true, example: null },
  ]),
};

const loreGlossaryTerm = {
  id: "g-1", term: "Lore", note: "re-cinq's software factory platform", heard_as: ["Lord"],
};

async function openReview(t, item, { glossary = [loreGlossaryTerm], glossaryStatus = 200, items = [item], decideDelayMs = 0, decideRefusal = null } = {}) {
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
  const decisions = [];
  const rejections = [];
  const glossaryPuts = [];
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
    if (route.request().method() === "POST" && pathname.startsWith("/api/v1/kbs/one/review/")) {
      decisions.push({ pathname, body: route.request().postDataJSON() });
      if (decideDelayMs) await new Promise((resolve) => setTimeout(resolve, decideDelayMs));
      if (decideRefusal) return route.fulfill({ status: 409, json: decideRefusal });
      return route.fulfill({ json: { ok: true } });
    }
    if (route.request().method() === "POST" && /^\/api\/v1\/kbs\/one\/facts\/[^/]+\/reject$/.test(pathname)) {
      rejections.push(pathname);
      return route.fulfill({ json: { ok: true } });
    }
    if (pathname === "/api/v1/kbs/one/glossary") {
      if (route.request().method() === "PUT") {
        glossaryPuts.push(route.request().postDataJSON());
        return route.fulfill({ json: { id: "g-1", ...route.request().postDataJSON() } });
      }
      if (glossaryStatus !== 200) return route.fulfill({ status: glossaryStatus, json: { error: "glossary unavailable" } });
      return route.fulfill({ json: glossary });
    }
    if (pathname === "/api/v1/kbs/one/review") {
      return route.fulfill({ json: { counts, queue: "duplicates", items } });
    }
    return route.fulfill({ json: {} });
  });
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/kb/one/review?queue=duplicates`);
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/kb/one/review?queue=duplicates`);
  return { page, errors, decisions, rejections, glossaryPuts };
}

const productExample = {
  quote: "Ludwig Pfann: And Laura is running there, and you can attach a repo.",
  filename: "Lore introduction(1).docx",
  document_id: "doc-intro",
  chunk_id: "chunk-3",
};
const misheardTitle = {
  ...duplicate,
  id: "pair-2",
  left: {
    ...side("laura", "Laura", [
      { fact_id: "f-laura-title", name: "Laura", primary: true, example: productExample },
    ]),
    type_label: "SoftwareApplication",
  },
  right: side("lore-product", "Lore product", [
    { fact_id: "f-lore-product", name: "Lore product", primary: true, example: null },
  ]),
};

const misheardName = {
  ...misheardTitle,
  right: side("lore-name", "Lore", [
    { fact_id: "f-lore-name", name: "Lore", primary: true, example: null },
  ]),
};

test("Duplicate card shows Laura's quote and passage link when its name chip is activated", { timeout: 45_000 }, async (t) => {
  const { page, errors } = await openReview(t, duplicate);
  await page.getByText("Lore project", { exact: true }).waitFor();
  await page.getByRole("button", { name: "Laura", exact: true }).click();
  await page.getByText(lauraExample.quote).waitFor();
  const passage = page.getByRole("link", { name: /Agentic PDLC & Factory – Daily 2\.vtt/ });
  const href = new URL(await passage.getAttribute("href"), "http://localhost");
  assert.equal(href.pathname, "/kb/one/doc/doc-daily-2");
  assert.equal(href.searchParams.get("chunk"), "chunk-17");
  assert.deepEqual(errors, []);
});

test("Duplicate card shows primary title Laura's quote and passage link without a click", { timeout: 45_000 }, async (t) => {
  const { page, errors } = await openReview(t, misheardTitle);
  await page.getByText("Lore product", { exact: true }).waitFor();
  await page.getByText(productExample.quote).waitFor();
  const passage = page.getByRole("link", { name: /Lore introduction\(1\)\.docx/ });
  const href = new URL(await passage.getAttribute("href"), "http://localhost");
  assert.equal(href.pathname, "/kb/one/doc/doc-intro");
  assert.equal(href.searchParams.get("chunk"), "chunk-3");
  assert.deepEqual(errors, []);
});

test("Duplicate card hides primary title Laura's quote when the open title is clicked", { timeout: 45_000 }, async (t) => {
  const { page, errors } = await openReview(t, misheardTitle);
  await page.getByText(productExample.quote).waitFor();
  await page.getByRole("button", { name: "Laura", exact: true }).click();
  await page.getByText(productExample.quote).waitFor({ state: "hidden" });
  assert.deepEqual(errors, []);
});

test("Duplicate card switches from primary title Laura's open quote to alias Laura app's quote when the alias is clicked", { timeout: 45_000 }, async (t) => {
  const { page, errors } = await openReview(t, {
    ...misheardTitle,
    left: {
      ...misheardTitle.left,
      names: [
        ...misheardTitle.left.names,
        { fact_id: "f-laura-app", name: "Laura app", primary: false, example: lauraExample },
      ],
    },
  });
  await page.getByText(productExample.quote).waitFor();
  await page.getByRole("button", { name: "Laura app", exact: true }).click();
  await page.getByText(lauraExample.quote).waitFor();
  await page.getByText(productExample.quote).waitFor({ state: "hidden" });
  assert.deepEqual(errors, []);
});

test("Duplicate card posts merge with name Lore when Merge as Lore is clicked", { timeout: 45_000 }, async (t) => {
  const { page, errors, decisions } = await openReview(t, misheardName);
  await page.getByRole("button", { name: "Merge as Laura", exact: true }).waitFor();
  await Promise.all([
    page.waitForResponse((response) => response.request().method() === "POST"),
    page.getByRole("button", { name: "Merge as Lore", exact: true }).click(),
  ]);
  assert.deepEqual(decisions, [
    {
      pathname: "/api/v1/kbs/one/review/pair-2",
      body: { action: "merge", rationale: null, name: "Lore", misheard: false },
    },
  ]);
  assert.deepEqual(errors, []);
});

const mishearingLabel = "The name not kept is a mishearing (add it to the glossary)";

test("Duplicate card posts merge with name Lore and misheard true when the mishearing box is ticked and the glossary has Lore", { timeout: 45_000 }, async (t) => {
  const { page, errors, decisions } = await openReview(t, misheardName);
  await page.getByRole("checkbox", { name: mishearingLabel }).check();
  await Promise.all([
    page.waitForResponse((response) => response.request().method() === "POST"),
    page.getByRole("button", { name: "Merge as Lore", exact: true }).click(),
  ]);
  assert.deepEqual(decisions, [
    {
      pathname: "/api/v1/kbs/one/review/pair-2",
      body: { action: "merge", rationale: null, name: "Lore", misheard: true },
    },
  ]);
  assert.deepEqual(errors, []);
});

test("Duplicate card posts merge with misheard true and glossary_note once the note is typed when the mishearing box is ticked and the glossary is empty", { timeout: 45_000 }, async (t) => {
  const { page, errors, decisions } = await openReview(t, misheardName, { glossary: [] });
  await page.getByRole("checkbox", { name: mishearingLabel }).check();
  await page.getByRole("button", { name: "Merge as Lore", exact: true }).click();
  const note = page.getByRole("textbox", { name: "What is Lore?" });
  await note.fill("re-cinq's software factory platform");
  assert.deepEqual(decisions, []);
  await Promise.all([
    page.waitForResponse((response) => response.request().method() === "POST"),
    page.getByRole("button", { name: "Add to glossary and merge", exact: true }).click(),
  ]);
  assert.deepEqual(decisions, [
    {
      pathname: "/api/v1/kbs/one/review/pair-2",
      body: {
        action: "merge",
        rationale: null,
        name: "Lore",
        misheard: true,
        glossary_note: "re-cinq's software factory platform",
      },
    },
  ]);
  assert.deepEqual(errors, []);
});

test("Duplicate card rejects fact f-law once when name law is removed and confirmed", { timeout: 45_000 }, async (t) => {
  const { page, errors, rejections } = await openReview(t, duplicate);
  await page.getByRole("button", { name: "law", exact: true }).click();
  await page.getByRole("button", { name: "Remove", exact: true }).click();
  assert.deepEqual(rejections, []);
  await Promise.all([
    page.waitForResponse((response) => response.request().method() === "POST" && response.url().endsWith("/reject")),
    page.getByRole("button", { name: "Remove", exact: true }).click(),
  ]);
  assert.deepEqual(rejections, ["/api/v1/kbs/one/facts/f-law/reject"]);
  assert.deepEqual(errors, []);
});

test("Duplicate card rejects f-laura and saves Lore's glossary entry with heard_as Lord and Laura when Laura is removed as a mishearing", { timeout: 45_000 }, async (t) => {
  const { page, errors, rejections, glossaryPuts } = await openReview(t, duplicate);
  await page.getByRole("button", { name: "Laura", exact: true }).click();
  await page.getByRole("button", { name: "Remove", exact: true }).click();
  await Promise.all([
    page.waitForResponse((response) => response.request().method() === "POST" && response.url().endsWith("/reject")),
    page.waitForResponse((response) => response.request().method() === "PUT" && response.url().endsWith("/glossary")),
    page.getByRole("button", { name: "Remove and add as a mishearing of Lore", exact: true }).click(),
  ]);
  assert.deepEqual(rejections, ["/api/v1/kbs/one/facts/f-laura/reject"]);
  assert.deepEqual(glossaryPuts, [
    { term: "Lore", note: "re-cinq's software factory platform", heard_as: ["Lord", "Laura"] },
  ]);
  assert.deepEqual(errors, []);
});

test("Duplicate card saves Lore's glossary entry with heard_as Laura then rejects f-laura when Laura is removed as a mishearing with an empty glossary", { timeout: 45_000 }, async (t) => {
  const { page, errors, rejections, glossaryPuts } = await openReview(t, duplicate, { glossary: [] });
  await page.getByRole("button", { name: "Laura", exact: true }).click();
  await page.getByRole("button", { name: "Remove", exact: true }).click();
  await page.getByRole("button", { name: "Remove and add as a mishearing of Lore", exact: true }).click();
  const note = page.getByRole("textbox", { name: "What Lore is" });
  await note.fill("re-cinq's software factory platform");
  assert.deepEqual(rejections, []);
  await Promise.all([
    page.waitForResponse((response) => response.request().method() === "POST" && response.url().endsWith("/reject")),
    page.waitForResponse((response) => response.request().method() === "PUT" && response.url().endsWith("/glossary")),
    page.getByRole("button", { name: "Save as mishearing", exact: true }).click(),
  ]);
  assert.deepEqual(glossaryPuts, [
    { term: "Lore", note: "re-cinq's software factory platform", heard_as: ["Laura"] },
  ]);
  assert.deepEqual(rejections, ["/api/v1/kbs/one/facts/f-laura/reject"]);
  assert.deepEqual(errors, []);
});

test("Duplicate card disables the mishearing box when the glossary fails with 500", { timeout: 45_000 }, async (t) => {
  const { page, errors } = await openReview(t, misheardName, { glossaryStatus: 500 });
  await page.getByRole("button", { name: "Merge as Lore", exact: true }).waitFor();
  assert.equal(await page.getByRole("checkbox", { name: mishearingLabel }).isDisabled(), true);
  assert.deepEqual(errors, []);
});

test("Duplicate card offers no mishearing removal and sends no glossary PUT when Laura is removed while the glossary fails with 500", { timeout: 45_000 }, async (t) => {
  const { page, errors, glossaryPuts } = await openReview(t, duplicate, { glossaryStatus: 500 });
  await page.getByRole("button", { name: "Laura", exact: true }).click();
  await page.getByRole("button", { name: "Remove", exact: true }).click();
  await page.getByText("Remove this name?").waitFor();
  assert.equal(await page.getByRole("button", { name: "Remove and add as a mishearing of Lore", exact: true }).count(), 0);
  assert.deepEqual(glossaryPuts, []);
  assert.deepEqual(errors, []);
});

test("Duplicate card pair-1 stays disabled and decided once when pair-2 is merged while pair-1 is still pending", { timeout: 45_000 }, async (t) => {
  const { page, errors, decisions } = await openReview(t, duplicate, {
    items: [duplicate, misheardTitle], decideDelayMs: 1_500,
  });
  const cardOf = (name) => page.locator("div.glass").filter({ hasText: name })
    .filter({ has: page.getByRole("button", { name: "Keep separate", exact: true }) }).last();
  const pairOne = cardOf("Lore project");
  const pairTwo = cardOf("Lore product");
  await pairTwo.waitFor();
  const decidedPair = (id) => page.waitForResponse((response) =>
    response.request().method() === "POST" && response.url().endsWith(`/review/${id}`));
  const responses = Promise.all([decidedPair("pair-1"), decidedPair("pair-2")]);
  await pairOne.getByRole("button", { name: "Merge as Lore", exact: true }).click();
  await pairTwo.getByRole("button", { name: "Merge as Laura", exact: true }).click();
  await page.waitForFunction(() => [...document.querySelectorAll("button")]
    .filter((button) => /^Merge as (Laura|Lore product)$/.test(button.textContent.trim()))
    .every((button) => button.disabled));
  assert.deepEqual(
    [
      await pairOne.getByRole("button", { name: "Merge as Lore", exact: true }).isDisabled(),
      await pairOne.getByRole("button", { name: "Merge as Lore project", exact: true }).isDisabled(),
      await pairOne.getByRole("button", { name: "Keep separate", exact: true }).isDisabled(),
    ],
    [true, true, true],
  );
  await responses;
  assert.deepEqual(decisions.map((decision) => decision.pathname).sort(), [
    "/api/v1/kbs/one/review/pair-1",
    "/api/v1/kbs/one/review/pair-2",
  ]);
  assert.deepEqual(errors, []);
});

test("Duplicate card shows This pair was already decided when Keep separate is refused with 409 review_decided", { timeout: 45_000 }, async (t) => {
  const { page, errors } = await openReview(t, duplicate, {
    decideRefusal: { error: "This pair was already decided", code: "review_decided" },
  });
  await page.getByRole("button", { name: "Keep separate", exact: true }).click();
  await page.getByText("This pair was already decided", { exact: true }).waitFor();
  assert.deepEqual(errors, []);
});

const markdownExample = {
  ...productExample,
  quote: "**Ludwig Pfann:** Laura does provide some measurements out-of-the-box.",
};

test("Duplicate card shows Ludwig Pfann: in bold without literal stars when the quote is markdown", { timeout: 45_000 }, async (t) => {
  const { page, errors } = await openReview(t, {
    ...misheardTitle,
    left: {
      ...misheardTitle.left,
      names: [{ fact_id: "f-laura-title", name: "Laura", primary: true, example: markdownExample }],
    },
  });
  const quote = page.locator("div.italic").filter({ hasText: "Laura does provide some measurements" });
  await quote.waitFor();
  assert.deepEqual(
    { bold: await quote.locator("strong").allTextContents(), hasStars: (await quote.textContent()).includes("**") },
    { bold: ["Ludwig Pfann:"], hasStars: false },
  );
  assert.deepEqual(errors, []);
});
