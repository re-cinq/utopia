import { describe, expect, it } from "vitest";
import type { LlmSettingsView } from "../api";
import { clearSubmittedDraft, deploymentDefault, modelSaveBody, savedModelFields } from "./modelSettingsDraft";

it("only discards the saved card's draft when the server normalizes back to the old value", () => {
  const saved = savedModelFields({ embed_model: "embed-model" });
  const chat = { chat_model: "draft-chat", chat_api_key: "chat-draft-key" };
  const embed = { embed_model: " embed-model " };
  const remaining = clearSubmittedDraft({ chat, embed }, "embed", embed);

  expect(remaining).toEqual({ chat });
  expect({ ...saved, ...remaining.embed }.embed_model).toBe("embed-model");
});

it("keeps edits made after the submitted draft was captured", () => {
  const submitted = { embed_model: "first", embed_api_key: "first-key" };
  const newer = { embed_model: "second", embed_api_key: "second-key" };
  const drafts = { embed: newer };
  expect(clearSubmittedDraft(drafts, "embed", submitted)).toBe(drafts);
  expect(clearSubmittedDraft(drafts, "embed", newer)).toEqual({});
});

describe("deployment default", () => {
  it("returns the Gemini 3 Flash default for a chat card with no settings of its own", () => {
    const saved: LlmSettingsView = {
      defaults: {
        chat_base_url: "https://aiplatform.googleapis.com/v1/projects/p/locations/global/endpoints/openapi",
        chat_model: "google/gemini-3-flash-preview",
      },
    };

    expect(deploymentDefault(saved, "chat")).toEqual({
      base_url: "https://aiplatform.googleapis.com/v1/projects/p/locations/global/endpoints/openapi",
      model: "google/gemini-3-flash-preview",
    });
  });

  it("returns null for a chat card on its own deepseek-flash", () => {
    const saved: LlmSettingsView = {
      chat_base_url: "https://api.deepseek.com/v1",
      chat_model: "deepseek-flash",
      defaults: {
        chat_base_url: "https://aiplatform.googleapis.com/v1/projects/p/locations/global/endpoints/openapi",
        chat_model: "google/gemini-3-flash-preview",
      },
    };

    expect(deploymentDefault(saved, "chat")).toBeNull();
  });

  it("returns the Gemini 3 Flash default for a chat card with only its own base URL saved", () => {
    const saved: LlmSettingsView = {
      chat_base_url: "https://api.deepseek.com/v1",
      defaults: {
        chat_base_url: "https://aiplatform.googleapis.com/v1/projects/p/locations/global/endpoints/openapi",
        chat_model: "google/gemini-3-flash-preview",
      },
    };

    expect(deploymentDefault(saved, "chat")).toEqual({
      base_url: "https://aiplatform.googleapis.com/v1/projects/p/locations/global/endpoints/openapi",
      model: "google/gemini-3-flash-preview",
    });
  });

  it("returns the Gemini 3 Flash default for a chat card with only its own deepseek-flash model saved", () => {
    const saved: LlmSettingsView = {
      chat_model: "deepseek-flash",
      defaults: {
        chat_base_url: "https://aiplatform.googleapis.com/v1/projects/p/locations/global/endpoints/openapi",
        chat_model: "google/gemini-3-flash-preview",
      },
    };

    expect(deploymentDefault(saved, "chat")).toEqual({
      base_url: "https://aiplatform.googleapis.com/v1/projects/p/locations/global/endpoints/openapi",
      model: "google/gemini-3-flash-preview",
    });
  });

  it("returns the locked Gemini 3 Flash default for a chat card with its own deepseek-flash saved", () => {
    const saved: LlmSettingsView = {
      chat_base_url: "https://api.deepseek.com/v1",
      chat_model: "deepseek-flash",
      defaults: {
        chat_base_url: "https://aiplatform.googleapis.com/v1/projects/p/locations/global/endpoints/openapi",
        chat_model: "google/gemini-3-flash-preview",
        locked: true,
      },
    };

    expect(deploymentDefault(saved, "chat")).toEqual({
      base_url: "https://aiplatform.googleapis.com/v1/projects/p/locations/global/endpoints/openapi",
      model: "google/gemini-3-flash-preview",
      locked: true,
    });
  });

  it("returns gemini-embedding-001 for the embed card and null for a chat card without a default", () => {
    const saved: LlmSettingsView = {
      defaults: {
        embed_base_url: "https://aiplatform.googleapis.com/v1/projects/p/locations/global",
        embed_model: "google/gemini-embedding-001",
        embed_dim: 3072,
      },
    };

    expect(deploymentDefault(saved, "embed")).toEqual({
      base_url: "https://aiplatform.googleapis.com/v1/projects/p/locations/global",
      model: "google/gemini-embedding-001",
    });
    expect(deploymentDefault(saved, "chat")).toBeNull();
  });
});

describe("saved model fields", () => {
  it("leaves the chat and embedding inputs empty for a view holding only deployment defaults", () => {
    const saved: LlmSettingsView = {
      defaults: {
        chat_base_url: "https://aiplatform.googleapis.com/v1/projects/p/locations/global/endpoints/openapi",
        chat_model: "google/gemini-3-flash-preview",
        embed_base_url: "https://aiplatform.googleapis.com/v1/projects/p/locations/global",
        embed_model: "google/gemini-embedding-001",
        embed_dim: 3072,
      },
    };

    const fields = savedModelFields(saved);

    expect([fields.chat_base_url, fields.chat_model, fields.embed_base_url, fields.embed_model]).toEqual([
      "",
      "",
      "",
      "",
    ]);
  });
});

describe("model save body", () => {
  it("keeps the saved bge-m3 dimension 1024 when the chat card saves deepseek-flash", () => {
    const view: LlmSettingsView = {
      embed_base_url: "http://localhost:11434/v1",
      embed_model: "bge-m3",
      embed_dim: 1024,
    };
    const form = {
      ...savedModelFields(view),
      chat_base_url: "https://api.deepseek.com/v1",
      chat_model: "deepseek-flash",
      chat_api_key: "sk-new",
      chat_reasoning_effort: "low",
    };

    expect(modelSaveBody("chat", view, form)).toEqual({
      chat_base_url: "https://api.deepseek.com/v1",
      chat_model: "deepseek-flash",
      chat_api_key: "sk-new",
      chat_reasoning_effort: "low",
      embed_base_url: "http://localhost:11434/v1",
      embed_model: "bge-m3",
      embed_dim: 1024,
    });
  });

  it("drops the bge-m3 dimension 1024 when the embed card saves nomic-embed-text", () => {
    const view: LlmSettingsView = {
      chat_base_url: "https://api.deepseek.com/v1",
      chat_model: "deepseek-flash",
      embed_base_url: "http://localhost:11434/v1",
      embed_model: "bge-m3",
      embed_dim: 1024,
    };
    const form = {
      ...savedModelFields(view),
      embed_model: "nomic-embed-text",
      embed_api_key: "sk-embed",
    };

    expect(modelSaveBody("embed", view, form)).toEqual({
      chat_base_url: "https://api.deepseek.com/v1",
      chat_model: "deepseek-flash",
      embed_base_url: "http://localhost:11434/v1",
      embed_model: "nomic-embed-text",
      embed_api_key: "sk-embed",
      embed_dim: null,
    });
  });

  it("sends an empty chat group when the embed card saves under a locked Gemini 3 Flash default", () => {
    const view: LlmSettingsView = {
      chat_base_url: "https://api.deepseek.com/v1",
      chat_model: "deepseek-flash",
      embed_base_url: "http://localhost:11434/v1",
      embed_model: "bge-m3",
      embed_dim: 1024,
      defaults: {
        chat_base_url: "https://aiplatform.googleapis.com/v1/projects/p/locations/global/endpoints/openapi",
        chat_model: "google/gemini-3-flash-preview",
        locked: true,
      },
    };
    const form = { ...savedModelFields(view), embed_api_key: "sk-embed" };

    expect(modelSaveBody("embed", view, form)).toEqual({
      chat_base_url: "",
      chat_model: "",
      embed_base_url: "http://localhost:11434/v1",
      embed_model: "bge-m3",
      embed_api_key: "sk-embed",
      embed_dim: 1024,
    });
  });
});
