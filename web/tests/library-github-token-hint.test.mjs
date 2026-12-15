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

const hint = "Leave empty to read through the GitHub App, if an admin installed it on this repository's owner.";
const kindLabel = { github_issues: "GitHub issues", github_repo: "GitHub repository files", gitlab_issues: "GitLab issues", gitlab_repo: "GitLab project files" };

async function openForm(t, modal, kind) {
  const { page, open } = await launchPage(t, entry, [exportModals]);
  await page.route("**/api/**", (route) => route.fulfill({ json: {} }));
  await open(`/host/library?modal=${modal}&kind=${kind}`);
  const dialog = page.getByRole("dialog");
  await dialog.waitFor();
  if (modal === "create") {
    await dialog.getByRole("button", { name: "Folder", exact: true }).click();
    await page.getByRole("menuitemradio", { name: kindLabel[kind], exact: true }).click();
  }
  await dialog.getByText("token", { exact: false }).first().waitFor();
  return dialog;
}

for (const modal of ["create", "edit"]) {
  for (const kind of ["gitlab_issues", "gitlab_repo"]) {
    test(`${modal} form for ${kind} does not mention the GitHub App`, { timeout: 45_000 }, async (t) => {
      const dialog = await openForm(t, modal, kind);
      assert.equal(await dialog.getByText(hint, { exact: true }).count(), 0);
    });
  }
  for (const kind of ["github_issues", "github_repo"]) {
    test(`${modal} form for ${kind} says to leave the token empty to read through the GitHub App`, { timeout: 45_000 }, async (t) => {
      const dialog = await openForm(t, modal, kind);
      await dialog.getByText(hint, { exact: true }).waitFor();
    });
  }
}
