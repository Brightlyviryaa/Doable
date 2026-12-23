// A stand-in for the npm packages of services, in the same form as those.
const fs = require("node:fs");
const action = (displayName, run, props = {}) => ({ name: displayName, displayName, description: `${displayName} it`, props, run });
const get = async (url, init) => (await fetch(url, init)).json();
const actions = {
  ask: action("Ask", async ({ auth, propsValue, project }) => ({ auth, props: propsValue, projectId: project.id })),
  other: action("Other", async () => 1n),
  fail: action("Fail", async () => { throw new Error("It is broken"); }),
  ask_chatgpt: action("ChatGPT", async () => ({ answer: 42 }), { prompt: { type: "LONG_TEXT", required: true } }),
  generate_image: action("Image", async ({ files }) => files.write({ fileName: "a.png", data: Buffer.from("picture") })),
  keep: action("Keep", async ({ store, propsValue: { scope } }) => {
    const before = await store.get("a", scope);
    await store.put("a", { count: (before?.count ?? 0) + 1 }, scope);
    return (await store.get("a", scope)).count;
  }),
  forget: action("Forget", async ({ store }) => { await store.delete("a", "FLOW"); return store.get("a", "FLOW"); }),
  other_service: action("Connection", ({ connections, propsValue }) => connections.get(propsValue.name)),
  request: action("Request", ({ propsValue: { url, body } }) => get(url, body && { method: "POST", body, headers: { authorization: "Bearer hidden" } })),
  never: action("Never", () => new Promise(() => {})),
  busy: action("Busy", () => { while (true); }),
  exit: action("Exit", () => process.exit(1)),
  look: action("Look", async ({ propsValue }) => {
    const attempt = (what) => { try { return String(what()).length; } catch (error) { return error.code; } };
    return {
      read: attempt(() => fs.readFileSync(propsValue.file)), names: Object.keys(process.env),
      run: attempt(() => require("node:child_process").execSync("id")),
    };
  }),
};
exports.service = {
  displayName: "Service",
  auth: { type: "SECRET_TEXT", validate: async ({ auth }) => {
    try { await fetch(auth); return { valid: true }; } catch (error) { return { valid: false, error: error.cause?.message ?? error.message }; }
  } },
  actions: () => actions,
};
