import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

// The model cards on the settings page take a model name right before an API key field. A browser that knows a saved login for the site
// fills the user's email into that text field and a saved password into the key field, and one Save stores both: on 2 Dec 2026 the chat
// model of the internal deployment became the admin's email address this way. Every field of the model cards therefore declares how the
// browser may fill it: text fields "off", key fields "new-password", which also keeps password managers from treating the card as a login.
const source = readFileSync(new URL("./Settings.tsx", import.meta.url), "utf8");

/** Every `<Input … />` element bound to the model settings draft (`value={form.…}`), with the line it starts on */
function modelCardInputs(): { line: number; element: string }[] {
  const found: { line: number; element: string }[] = [];
  for (const match of source.matchAll(/<Input\b/g)) {
    const start = match.index ?? 0;
    const element = source.slice(start, source.indexOf("/>", start) + 2);
    if (element.includes("value={form.")) {
      found.push({ line: source.slice(0, start).split("\n").length, element });
    }
  }
  return found;
}

describe("model settings fields and browser autofill", () => {
  it("finds the fields of all four model cards", () => {
    // chat, embedding, OCR and transcription: a scan that found nothing would pass the checks below for the wrong reason
    expect(modelCardInputs().length).toBeGreaterThanOrEqual(13);
  });

  it("asks the browser not to fill a key field with a saved password", () => {
    const keys = modelCardInputs().filter((i) => i.element.includes('type="password"'));
    expect(keys.length).toBe(4);
    for (const key of keys) {
      expect(key.element, `Settings.tsx:${key.line}`).toContain('autoComplete="new-password"');
    }
  });

  it("asks the browser not to fill a model name or address with a saved login", () => {
    const text = modelCardInputs().filter((i) => !i.element.includes('type="password"'));
    for (const field of text) {
      expect(field.element, `Settings.tsx:${field.line}`).toContain('autoComplete="off"');
    }
  });
});
