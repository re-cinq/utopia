import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { providerEntry, launchPage } from "./support/page-harness.mjs";

// Library.tsx does not export its source modals; the harness exports them from the in-memory transform only.
const root = fileURLToPath(new URL("../", import.meta.url));
const exportModals = {
  name: "library-modals-export",
  enforce: "pre",
  transform(code, id) {
    if (id.split("?")[0] === `${root}src/pages/Library.tsx`) return `${code}\nexport { SourceModal, SourceEditModal };\n`;
  },
};

const entry = providerEntry({
  imports: "import { SourceModal, SourceEditModal } from '/src/pages/Library.tsx';",
  setup: `const kind = new URLSearchParams(location.search).get('kind');
const source = { id: 's1', kind, name: 'Source', icon: null, config: { repo: 'o/r', project: 'g/p' },
  last_sync_status: 'never', last_sync_at: null, last_sync_error: null, sync_interval_minutes: null, sync_cron: null,
  missing_count: 0, last_sync_added: 0 };
const Host = () => new URLSearchParams(location.search).get('modal') === 'edit'
  ? React.createElement(SourceEditModal, { kbId: 'one', source, onDone() {}, onDelete: async () => {} })
  : React.createElement(SourceModal, { kbId: 'one', onDone() {} });`,
  element: "React.createElement(Host)",
});

const keepHint = "Leave empty to keep the stored token, if there is one.";
const clearLabel = "Stop using a stored token and read through the GitHub App";
const hint = "Leave empty to read through the GitHub App, if an admin installed it on this repository's owner.";
const kindLabel = { github_issues: "GitHub issues", github_repo: "GitHub repository files", gitlab_issues: "GitLab issues", gitlab_repo: "GitLab project files" };

async function openForm(t, modal, kind) {
  const { page, open } = await launchPage(t, entry, [exportModals]);
  const edits = [];
  await page.route("**/api/**", (route) => {
    const request = route.request();
    if (request.method() === "PATCH") edits.push(request.postDataJSON());
    return route.fulfill({ json: {} });
  });
  await open(`/host/library?modal=${modal}&kind=${kind}`);
  const dialog = page.getByRole("dialog");
  await dialog.waitFor();
  if (modal === "create") {
    await dialog.getByRole("button", { name: "Folder", exact: true }).click();
    await page.getByRole("menuitemradio", { name: kindLabel[kind], exact: true }).click();
  }
  await dialog.getByText("token", { exact: false }).first().waitFor();
  return { dialog, page, edits };
}

for (const modal of ["create", "edit"]) {
  for (const kind of ["gitlab_issues", "gitlab_repo"]) {
    test(`${modal} form for ${kind} does not mention the GitHub App`, { timeout: 45_000 }, async (t) => {
      const { dialog } = await openForm(t, modal, kind);
      assert.equal(await dialog.getByText(hint, { exact: true }).count(), 0);
    });
  }
  for (const kind of ["github_issues", "github_repo"]) {
    const shown = modal === "create" ? hint : keepHint;
    test(`${modal} form for ${kind} says: ${shown}`, { timeout: 45_000 }, async (t) => {
      const { dialog } = await openForm(t, modal, kind);
      await dialog.getByText(shown, { exact: true }).waitFor();
    });
  }
}

async function save(page) {
  await page.getByRole("dialog").getByRole("textbox").first().fill("Renamed source");
  await page.getByRole("dialog").getByRole("button", { name: "Save changes", exact: true }).click();
}

test("the create form offers no checkbox to stop using a stored token", { timeout: 45_000 }, async (t) => {
  const { dialog } = await openForm(t, "create", "github_repo");
  assert.equal(await dialog.getByText(clearLabel, { exact: true }).count(), 0);
});

for (const kind of ["gitlab_issues", "gitlab_repo"]) {
  test(`the checkbox is not offered for ${kind}`, { timeout: 45_000 }, async (t) => {
    const { dialog } = await openForm(t, "edit", kind);
    assert.equal(await dialog.getByText(clearLabel, { exact: true }).count(), 0);
  });
}

for (const kind of ["github_issues", "github_repo"]) {
  test(`saving an edited ${kind} source without ticking the box sends no auth_header`, { timeout: 45_000 }, async (t) => {
    const { page, edits } = await openForm(t, "edit", kind);
    await save(page);
    await page.waitForRequest((request) => request.method() === "PATCH").catch(() => {});
    assert.equal(edits.length, 1);
    assert.equal("auth_header" in edits[0].config, false);
  });

  test(`ticking the box sends auth_header null for ${kind}`, { timeout: 45_000 }, async (t) => {
    const { dialog, page, edits } = await openForm(t, "edit", kind);
    await dialog.getByText(clearLabel, { exact: true }).click();
    await save(page);
    await page.waitForRequest((request) => request.method() === "PATCH").catch(() => {});
    assert.equal(edits.length, 1);
    assert.equal(edits[0].config.auth_header, null);
  });

  test(`ticking the box disables the ${kind} token field`, { timeout: 45_000 }, async (t) => {
    const { dialog } = await openForm(t, "edit", kind);
    await dialog.getByText(clearLabel, { exact: true }).click();
    assert.equal(await dialog.getByPlaceholder("Bearer ghp_…").isDisabled(), true);
  });
}
