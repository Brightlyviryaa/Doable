// Runs the code of services, which are npm packages. It gets a question for each
// line on its input, and says what it does and finds as lines. What needs the
// database or a file is asked back. Its arguments are the folder with the
// packages, the largest answer, and "private" if servers in this network may be
// reached.
(async () => {
  const { AsyncLocalStorage } = require("node:async_hooks");
  const dns = require("node:dns");
  const net = require("node:net");
  const { createRequire } = require("node:module");
  const { join } = require("node:path");
  const { pathToFileURL } = require("node:url");
  const [, code, most, reach] = process.argv;

  // Only answers may come out here.
  const out = process.stdout.write.bind(process.stdout);
  process.stdout.write = process.stderr.write.bind(process.stderr);
  const text = (value) => JSON.stringify(value, (_, one) => (typeof one === "bigint" ? one.toString() : one));
  const say = (id, value) => {
    const line = text({ id, ...value });
    if (Buffer.byteLength(line) > Number(most)) throw new Error("The answer is too large");
    out(line + "\n");
  };

  // One service that forgets to wait for something must not stop the others.
  for (const event of ["uncaughtException", "unhandledRejection"]) {
    process.on(event, (error) => console.error(event, error?.message ?? error));
  }

  // People say where some services are. That must not lead into this network.
  if (reach !== "private") {
    const inside = new net.BlockList();
    for (const [address, bits] of [
      ["0.0.0.0", 8], ["10.0.0.0", 8], ["100.64.0.0", 10], ["127.0.0.0", 8], ["169.254.0.0", 16], ["172.16.0.0", 12],
      ["192.168.0.0", 16], ["198.18.0.0", 15], ["224.0.0.0", 3],
    ]) inside.addSubnet(address, bits, "ipv4");
    for (const [address, bits] of [
      ["::", 127], ["64:ff9b::", 96], ["2002::", 16], ["fc00::", 7], ["fe80::", 10], ["ff00::", 8],
    ]) inside.addSubnet(address, bits, "ipv6");
    const refused = (address) => inside.check(address, net.isIPv6(address) ? "ipv6" : "ipv4");
    const wrong = () => new Error("The address is in a private network");
    const connect = net.Socket.prototype.connect;
    net.Socket.prototype.connect = function (...given) {
      const all = Array.isArray(given[0]) ? given[0] : net._normalizeArgs(given);
      const host = all[0].host ?? "localhost";
      if (all[0].path || (net.isIP(host) && refused(host))) {
        process.nextTick(() => this.destroy(wrong()));
        return this;
      }
      const lookup = all[0].lookup ?? dns.lookup;
      const checked = (name, options, done) =>
        lookup(name, options, (error, found, family) => {
          if (error) return done(error);
          if (!Array.isArray(found)) return refused(found) ? done(wrong()) : done(null, found, family);
          const open = found.filter(({ address }) => !refused(address));
          return open.length > 0 ? done(null, open) : done(wrong());
        });
      all[0] = { ...all[0], lookup: checked };
      return connect.call(this, all);
    };
  }

  // What services ask of others, for whoever looks why something failed.
  const calls = new AsyncLocalStorage();
  const cut = (value) => (value.length > 4096 ? `${value.slice(0, 4096)}... [cut]` : value);
  const start = async (answer) => {
    const kind = answer.headers.get("content-type") ?? "";
    if (!/json|text|xml/.test(kind) || kind.includes("event-stream") || !answer.body) return null;
    const reader = answer.clone().body.getReader();
    const decoder = new TextDecoder();
    let said = "";
    while (said.length <= 4096) {
      const { done, value } = await reader.read();
      if (done) return said;
      said += decoder.decode(value, { stream: true });
    }
    void reader.cancel().catch(() => {});
    return cut(said);
  };
  const fetch = globalThis.fetch;
  globalThis.fetch = async (input, init) => {
    const call = calls.getStore();
    if (!call) return fetch(input, init);
    const headers = new Headers(init?.headers ?? input?.headers);
    for (const [name, value] of Object.entries(call.headers)) if (!headers.has(name)) headers.set(name, value);
    const url = String(input?.url ?? input);
    const method = (init?.method ?? input?.method ?? "GET").toUpperCase();
    const body = init?.body;
    const given = typeof body === "string" || body instanceof URLSearchParams ? cut(String(body)) : body ? "[not text]" : null;
    const http = { seq: ++call.count, method, url, requestHeaders: Object.fromEntries(headers), requestBody: given };
    say(call.id, { http });
    const from = Date.now();
    const end = (more) => say(call.id, { http: { seq: http.seq, durationMs: Date.now() - from, ...more } });
    try {
      const answer = await fetch(input, { ...init, headers });
      const responseBody = await start(answer).catch(() => null);
      end({ statusCode: answer.status, responseHeaders: Object.fromEntries(answer.headers), responseBody });
      return answer;
    } catch (error) {
      end({ statusCode: null, error: error?.cause?.message ?? error?.message ?? String(error) });
      throw error;
    }
  };

  const { resolve } = createRequire(join(code, "package.json"));
  const load = async (name) => {
    // Node keeps it.
    const parts = Object.values(await import(pathToFileURL(resolve(name)).href));
    const piece = parts.find((part) => part?.displayName && typeof part.actions === "function");
    if (!piece) throw new Error(`There is no service in ${name}`);
    return piece;
  };

  // Services say themselves how they want to be given a key.
  const kinds = (piece) => [piece.auth].flat().filter(Boolean);
  const signedIn = (piece, kind, access) => {
    if (kind !== "secret_text" || access?.secret_text === undefined) return access;
    const wanted = kinds(piece);
    if (wanted.length !== 1 || wanted[0].type !== "CUSTOM_AUTH") return access;
    const fields = Object.entries(wanted[0].props ?? {}).filter(([, one]) => one?.required);
    if (fields.length !== 1) return access;
    const props = { [fields[0][0]]: access.secret_text };
    return { ...props, ...access, props };
  };

  const waiting = new Map();
  let asked = 0;
  const context = ({ id, auth, props, server, project }) => {
    const ask = (what, more) =>
      new Promise((done, failed) => {
        const number = ++asked;
        waiting.set(number, [done, failed]);
        say(id, { ask: number, what, ...more });
      });
    return {
      auth,
      propsValue: props,
      executionType: "BEGIN",
      store: {
        put: async (key, value, scope) => (await ask("put", { key, value, scope }), value),
        get: (key, scope) => ask("get", { key, scope }),
        delete: async (key, scope) => void (await ask("delete", { key, scope })),
      },
      files: { write: ({ fileName, data }) => ask("file", { name: fileName, data: Buffer.from(data).toString("base64") }) },
      server: { apiUrl: server, publicUrl: server, token: "" },
      connections: { get: (key) => ask("connection", { key }) },
      // What only makes sense in a flow of several steps.
      tags: { add: async () => {} },
      output: { update: async () => {} },
      agent: { tools: async () => ({}) },
      project: { id: project, externalId: async () => undefined },
      flows: { current: { id: "doable", version: { id: "1" } }, list: async () => ({ data: [], next: null, previous: null }) },
      step: { name: "doable_action" },
      run: {
        id: crypto.randomUUID(),
        stop: () => ({ type: "STOP" }),
        pause: () => ({ type: "PAUSE" }),
        respond: () => ({}),
      },
      generateResumeUrl: () => "",
    };
  };

  const answers = {
    list: async (piece) =>
      Object.entries(piece.actions()).map(([name, { displayName, description, props }]) => ({
        name, displayName: displayName ?? name.replace(/[_-]/g, " "), description: description ?? "", props: props ?? {},
      })),
    run: async (piece, question) => {
      const action = piece.actions()[question.action];
      if (!action) throw new Error(`There is no action ${question.action}`);
      const auth = signedIn(piece, question.kind, question.auth);
      const call = { id: question.id, headers: question.headers ?? {}, count: 0 };
      return calls.run(call, () => action.run(context({ ...question, auth })));
    },
    // Whether the service finds that a key works, if it can tell.
    check: async (piece, { kind, given }) => {
      const type = { oauth2: "OAUTH2", secret_text: "SECRET_TEXT", custom_auth: "CUSTOM_AUTH", basic_auth: "BASIC_AUTH" }[kind];
      const auth = kinds(piece).find((one) => one.type === type && one.validate);
      const found = await auth?.validate({ auth: given });
      return { valid: found?.valid, error: found?.error };
    },
  };

  say(0, { ready: true });
  for await (const line of require("node:readline").createInterface({ input: process.stdin })) {
    const question = JSON.parse(line);
    if (question.ask) {
      const [done, failed] = waiting.get(question.ask) ?? [];
      waiting.delete(question.ask);
      question.error ? failed?.(new Error(question.error)) : done?.(question.value ?? null);
      continue;
    }
    const { id } = question;
    void load(question.package)
      .then((piece) => answers[question.do](piece, question))
      .then((done) => say(id, { done: done ?? null }))
      .catch((error) => say(id, { error: cut(String(error?.message || error)) }));
  }
  process.exit();
})().catch((error) => {
  console.error(error?.message ?? error);
  process.exit(1);
});
