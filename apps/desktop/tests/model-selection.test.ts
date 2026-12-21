import { test } from "node:test";
import assert from "node:assert/strict";
import type { ProviderInfo } from "@haarness/sdk";
import {
  parseModel,
  readModelRecents,
  selectModel,
  unlistedModel,
} from "../src/renderer/model-selection";

const provider = (
  id: string,
  authenticated = true,
  tools = true,
): ProviderInfo => ({
  id,
  name: id,
  authenticated,
  models: ["preferred", "other"].map((id) => ({
    id,
    displayName: id,
    tools,
    reasoning: true,
    images: true,
    reasoningEfforts: ["low", "high"],
  })),
});
const base = {
  providers: [provider("openai"), provider("custom")],
  recent: [],
};
test("model selection respects explicit, agent and configured choices before recents", () => {
  const input = {
    ...base,
    recent: [{ provider: "openai", model: "other" }],
    defaultProvider: "custom",
    defaultModel: "preferred",
    agentModel: "custom/other",
  };
  assert.deepEqual(selectModel(input), { provider: "custom", model: "other" });
  assert.deepEqual(selectModel({ ...input, agentModel: undefined }), {
    provider: "custom",
    model: "preferred",
  });
  assert.deepEqual(
    selectModel({
      ...input,
      explicit: { provider: "openai", model: "preferred" },
    }),
    { provider: "openai", model: "preferred" },
  );
});
test("automatic selection skips disconnected and stale candidates and prefers tool support", () => {
  const input = {
    ...base,
    providers: [
      provider("offline", false),
      provider("openai", true, false),
      provider("custom"),
    ],
    defaultProvider: "offline",
    defaultModel: "preferred",
    agentModel: "custom/deleted",
    recent: [
      { provider: "offline", model: "preferred" },
      { provider: "custom", model: "deleted" },
    ],
  };
  assert.deepEqual(selectModel(input), {
    provider: "custom",
    model: "preferred",
  });
  assert.equal(
    selectModel({ ...base, providers: [provider("offline", false)] }),
    undefined,
  );
});
test("a new chat reuses a model the person picked, not one an earlier chat was given", () => {
  // Nothing picked: the provider's own order (Haarness Cloud lists its
  // recommended model first), whatever earlier chats ran on.
  assert.deepEqual(selectModel(base), { provider: "openai", model: "preferred" });
  // Earlier chats' models, as Desktop once passed them, count for nothing.
  const earlier = {
    ...base,
    threads: [{ provider: "custom", model: "other", updatedAt: "2026-12-20", isSubagent: false }],
  } as Parameters<typeof selectModel>[0];
  assert.deepEqual(selectModel(earlier), { provider: "openai", model: "preferred" });
  assert.deepEqual(
    selectModel({ ...base, recent: [{ provider: "custom", model: "other" }] }),
    { provider: "custom", model: "other" },
  );
  // A provider-only default keeps the model picked on it.
  assert.deepEqual(
    selectModel({
      ...base,
      recent: [
        { provider: "custom", model: "other" },
        { provider: "openai", model: "other" },
      ],
      defaultProvider: "openai",
    }),
    { provider: "openai", model: "other" },
  );
});
test("provider-only defaults use that provider's preferred model and partial config resolves safely", () => {
  assert.deepEqual(selectModel({ ...base, defaultProvider: "custom" }), {
    provider: "custom",
    model: "preferred",
  });
  assert.deepEqual(selectModel({ ...base, defaultModel: "custom/other" }), {
    provider: "custom",
    model: "other",
  });
  assert.deepEqual(
    selectModel({
      ...base,
      defaultProvider: "custom",
      defaultModel: "removed",
      recent: [{ provider: "openai", model: "other" }],
    }),
    { provider: "openai", model: "other" },
  );
});
test("remembered selections are validated and model IDs can contain slashes", () => {
  const custom = provider("custom");
  custom.models[0].id = "vendor/model";
  assert.deepEqual(
    selectModel({ ...base, providers: [custom], defaultModel: "vendor/model" }),
    { provider: "custom", model: "vendor/model" },
  );
  assert.deepEqual(parseModel("custom/vendor/model"), {
    provider: "custom",
    model: "vendor/model",
  });
  assert.equal(parseModel("/model"), undefined);
  assert.equal(parseModel("provider/"), undefined);
  assert.deepEqual(
    readModelRecents([
      null,
      {},
      { provider: "", model: "x" },
      { provider: "custom", model: "preferred", title: "never send this" },
    ]),
    [{ provider: "custom", model: "preferred" }],
  );
});

test("disconnected, deleted and stale explicit choices resolve to available models", () => {
  for (const explicit of [
    { provider: "offline", model: "preferred" },
    { provider: "openai", model: "deleted" },
  ]) {
    assert.deepEqual(selectModel({ ...base, explicit }), {
      provider: "openai",
      model: "preferred",
    });
    assert.equal(selectModel({ ...base, providers: [], explicit }), undefined);
  }
  assert.equal(
    selectModel({
      ...base,
      providers: [provider("offline", false)],
      explicit: { provider: "offline", model: "preferred" },
    }),
    undefined,
  );
});

test("a chat's model its provider no longer lists is kept and told apart", () => {
  const providers = [provider("openai"), provider("custom", false)];
  assert.deepEqual(unlistedModel(providers, "openai/retired"), {
    provider: "openai",
    model: "retired",
  });
  assert.equal(unlistedModel(providers, "openai/preferred"), undefined);
  // A list not in yet, or a provider not signed in, decides nothing.
  assert.equal(unlistedModel([{ ...provider("openai"), models: [] }], "openai/retired"), undefined);
  assert.equal(unlistedModel(providers, "custom/retired"), undefined);
  assert.equal(unlistedModel(providers, ""), undefined);
});

test("a configured default the provider retired falls back to a recent, then the first connected", () => {
  const providers = [provider("openai"), provider("custom")];
  assert.deepEqual(
    selectModel({
      ...base,
      providers,
      defaultProvider: "openai",
      defaultModel: "retired",
      recent: [{ provider: "custom", model: "other" }],
    }),
    { provider: "custom", model: "other" },
  );
  assert.deepEqual(
    selectModel({ ...base, providers, defaultProvider: "openai", defaultModel: "retired" }),
    { provider: "openai", model: "preferred" },
  );
});

test("an automatic model passes over a Cloud account that cannot pay while another provider can answer", () => {
  const providers = [provider("haarness"), provider("ollama")];
  // Paying: Cloud has its usual place.
  assert.deepEqual(selectModel({ ...base, providers }), { provider: "haarness", model: "preferred" });
  // Cannot pay: the other connected provider answers.
  assert.deepEqual(selectModel({ ...base, providers, unpaid: ["haarness"] }), {
    provider: "ollama",
    model: "preferred",
  });
  // A model picked, configured or chosen for this chat is kept.
  assert.deepEqual(
    selectModel({ ...base, providers, unpaid: ["haarness"], recent: [{ provider: "haarness", model: "other" }] }),
    { provider: "haarness", model: "other" },
  );
  assert.deepEqual(
    selectModel({ ...base, providers, unpaid: ["haarness"], defaultProvider: "haarness", defaultModel: "other" }),
    { provider: "haarness", model: "other" },
  );
  assert.deepEqual(
    selectModel({ ...base, providers, unpaid: ["haarness"], explicit: { provider: "haarness", model: "other" } }),
    { provider: "haarness", model: "other" },
  );
  // Cloud alone stays the choice.
  assert.deepEqual(selectModel({ ...base, providers: [provider("haarness")], unpaid: ["haarness"] }), {
    provider: "haarness",
    model: "preferred",
  });
});
