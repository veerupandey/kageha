import { describe, expect, it } from "vitest";
import {
  formatContextWindow,
  groupModelsByProviderAndAccount,
  modelShortLabel,
  providerDisplayName,
} from "./modelGroups";
import type { ModelEntry } from "./types";

describe("modelGroups", () => {
  it("excludes retired providers from known labels and strips prefixes in short labels", () => {
    expect(providerDisplayName("openai-codex-app")).toBe("Codex");
    expect(providerDisplayName("commandcode-messages")).toBe("Command Code");
    expect(providerDisplayName("zai")).toBe("Z.ai");

    expect(modelShortLabel({ id: "openai/gpt-6.2-sol" })).toBe("gpt-6.2-sol");
    expect(modelShortLabel({ id: "gpt-6.2-sol", display_name: "GPT-6.2 Sol" })).toBe("GPT-6.2 Sol");
    expect(modelShortLabel({ id: "connection/0123456789abcdef0123456789abcdef/claude-opus-5" })).toBe("claude-opus-5");
  });

  it("formats context window sizes cleanly", () => {
    expect(formatContextWindow(undefined)).toBeNull();
    expect(formatContextWindow(0)).toBeNull();
    expect(formatContextWindow(1048576)).toBe("1M");
    expect(formatContextWindow(1050000)).toBe("1M");
    expect(formatContextWindow(2000000)).toBe("2M");
    expect(formatContextWindow(500000)).toBe("500K");
    expect(formatContextWindow(272000)).toBe("272K");
    expect(formatContextWindow(131072)).toBe("131K");
  });

  it("orders ready providers in priority order and keeps newest/flagship models first", () => {
    const models: ModelEntry[] = [
      { id: "zai-glm-5.3-flash", provider: "zai", display_name: "GLM 5.3 Flash", ready: true },
      { id: "zai-glm-5.3", provider: "zai", display_name: "GLM 5.3", ready: true },
      { id: "zai-glm-5.2", provider: "zai", display_name: "GLM 5.2", ready: true },
      { id: "claude-sonnet", provider: "anthropic", display_name: "Claude Sonnet 5", ready: true },
      { id: "claude-opus", provider: "anthropic", display_name: "Claude Opus 5", ready: true },
      { id: "claude-haiku-5-5", provider: "anthropic", display_name: "Claude Haiku 5.5", ready: true },
      { id: "claude-sonnet-5-5", provider: "anthropic", display_name: "Claude Sonnet 5.5", ready: true },
      { id: "gemini-flash-lite", provider: "gemini", display_name: "Gemini 3.5 Flash-Lite", ready: false },
      { id: "gemini-pro", provider: "gemini", display_name: "Gemini 3.1 Pro", ready: false },
      { id: "gpt-5.4-mini", provider: "openai", display_name: "GPT-5.4 Mini", ready: true },
      { id: "gpt-5.4", provider: "openai", display_name: "GPT-5.4", ready: true },
      { id: "gpt-6.2-sol", provider: "openai", display_name: "GPT-6.2 Sol", ready: true },
      { id: "gpt-6.2-astra", provider: "openai", display_name: "GPT-6.2 Astra", ready: true },
      { id: "gpt-codex-5.4-mini", provider: "openai-codex-app", display_name: "GPT-5.4 Mini", ready: true },
      { id: "gpt-codex-6.2-sol", provider: "openai-codex-app", display_name: "GPT-6.2 Sol", ready: true },
      { id: "cmd-ornith", provider: "commandcode", display_name: "Ornith 1.5 122B", ready: true },
      { id: "cmd-qwen", provider: "commandcode", display_name: "Qwen 3.7 Max", ready: true },
      { id: "cmd-minimax-3", provider: "commandcode", display_name: "MiniMax M3", ready: true },
      { id: "cmd-minimax-3.1", provider: "commandcode", display_name: "MiniMax M3.1 Flash", ready: true },
    ];

    const groups = groupModelsByProviderAndAccount(models);
    expect(groups.map((g) => g.providerId)).toEqual([
      "openai-codex-app",
      "openai",
      "anthropic",
      "commandcode",
      "zai",
      "gemini", // unready moves after ready providers
    ]);

    expect(groups[0].accounts[0].models.map((m) => m.id)).toEqual([
      "gpt-codex-6.2-sol",
      "gpt-codex-5.4-mini",
    ]);
    expect(groups[1].accounts[0].models.map((m) => m.id)).toEqual([
      "gpt-6.2-astra",
      "gpt-6.2-sol",
      "gpt-5.4",
      "gpt-5.4-mini",
    ]);
    expect(groups[2].accounts[0].models.map((m) => m.id)).toEqual([
      "claude-sonnet-5-5",
      "claude-haiku-5-5",
      "claude-opus",
      "claude-sonnet",
    ]);
    expect(groups[3].accounts[0].models.map((m) => m.id)).toEqual([
      "cmd-qwen",
      "cmd-minimax-3.1",
      "cmd-minimax-3",
      "cmd-ornith",
    ]);
    expect(groups[4].accounts[0].models.map((m) => m.id)).toEqual([
      "zai-glm-5.3",
      "zai-glm-5.3-flash",
      "zai-glm-5.2",
    ]);
    expect(groups[5].accounts[0].models.map((m) => m.id)).toEqual([
      "gemini-flash-lite",
      "gemini-pro",
    ]);
  });

  it("places unavailable or errored models after ready healthy ones and sorts multi-account buckets", () => {
    const models: ModelEntry[] = [
      { id: "w-err", provider: "openai", display_name: "GPT-6.2 Astra", ready: true, connection_id: "c2", connection_label: "Work", health: { status: "auth_error" } },
      { id: "p-ok", provider: "openai", display_name: "GPT-5.4", ready: true, connection_id: "c1", connection_label: "Personal" },
      { id: "def-off", provider: "openai", display_name: "GPT-6.2 Sol", ready: false },
      { id: "def-ok", provider: "openai", display_name: "GPT-5.4 Mini", ready: true },
    ];
    const [openai] = groupModelsByProviderAndAccount(models);
    expect(openai.accounts.map((a) => a.label)).toEqual(["Default", "Personal", "Work"]);
    expect(openai.accounts[0].models.map((m) => m.id)).toEqual(["def-ok", "def-off"]);
  });
});
