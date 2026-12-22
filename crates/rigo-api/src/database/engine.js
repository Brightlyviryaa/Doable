// The database of one app. It gets questions as lines on its input, that
// rigo-api has checked, and answers each with a line. Its arguments are the
// folder of PGlite, the folder of the data and the largest answer.
(async () => {
  const { join } = require("node:path");
  const { pathToFileURL } = require("node:url");
  const [, code, data, most] = process.argv;
  const load = (file) => import(pathToFileURL(join(code, "dist", file)).href);
  // PGlite asks this for numbers that everybody may know, and nothing else.
  process.binding = () => ({ fs: require("node:fs").constants });
  // Only answers may come out here.
  const out = process.stdout.write.bind(process.stdout);
  process.stdout.write = process.stderr.write.bind(process.stderr);
  const say = (answer) => {
    let line = JSON.stringify(answer, (_, value) => (typeof value === "bigint" ? value.toString() : value));
    if (Buffer.byteLength(line) > Number(most)) {
      const message = `The answer is larger than ${most} bytes. Ask for fewer rows or columns.`;
      line = JSON.stringify({ ok: false, error: { code: "PAYLOAD_TOO_LARGE", message } });
    }
    out(line + "\n");
  };

  const [{ PGlite }, { vector }] = await Promise.all([load("index.js"), load("vector/index.js")]);
  const db = await PGlite.create(data, { extensions: { vector } });
  // The owner of the database is not stopped by the rules of its tables, so
  // apps ask as somebody else, who cannot change who that is or for whom it asks.
  await db.exec(`
    DO $$ BEGIN
      IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'doable_app') THEN CREATE ROLE doable_app NOLOGIN; END IF;
    END $$;
    REVOKE EXECUTE ON FUNCTION pg_catalog.set_config(text, text, boolean) FROM PUBLIC;
    REVOKE UPDATE ON pg_catalog.pg_settings FROM PUBLIC;
    GRANT USAGE ON SCHEMA public TO doable_app;
    ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO doable_app;
    ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT USAGE, SELECT ON SEQUENCES TO doable_app;
    GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO doable_app;
    GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO doable_app;`);
  await db.syncToFs();

  const wrong = (error) => {
    const message = error?.message ?? String(error);
    const state = error?.code ?? "";
    let code = "INTERNAL";
    if (state === "42501" || /row-level security|policy/i.test(message)) code = "RLS_VIOLATION";
    else if (state === "57014") code = "TIMEOUT";
    else if (state === "53100" || /no space left/i.test(message)) code = "DISK_FULL";
    else if (state.startsWith("42") || /syntax error|does not exist|already exists/i.test(message)) code = "SYNTAX";
    return { ok: false, error: { code, message, pg_code: error?.code } };
  };

  // Money and long numbers come as text. Apps calculate with them, so they are
  // numbers, but for those that would become another number.
  const numbers = (rows, fields) => {
    const some = fields.filter((field) => [20, 790, 1700].includes(field.dataTypeID));
    for (const row of rows) {
      for (const { name, dataTypeID } of some) {
        const value = row[name];
        if (typeof value !== "string" || value === "") continue;
        const number = Number(value);
        if (Number.isFinite(number) && (dataTypeID !== 20 || Number.isSafeInteger(number))) row[name] = number;
      }
    }
  };

  const ask = async ({ op, sql, params, user, elevated, reads, most }) => {
    const result = await db.transaction(async (work) => {
      if (op === "exec") {
        if (params.length > 0) return work.query(sql, params);
        return (await work.exec(sql)).at(-1);
      }
      await work.query("SELECT set_config('app.user_id', $1, true)", [user]);
      await work.exec(elevated ? "SET TRANSACTION READ ONLY" : "SET LOCAL ROLE doable_app");
      return work.query(sql, params);
    });
    // Or it would be lost if this program is stopped.
    if (!reads) await db.syncToFs();
    const fields = (result?.fields ?? []).map(({ name, dataTypeID }) => ({ name, dataTypeID }));
    const all = result?.rows ?? [];
    const rows = reads ? all.slice(0, most) : all;
    numbers(rows, fields);
    const rowCount = reads ? rows.length : (result?.affectedRows ?? 0);
    return { ok: true, rows, rowCount, fields, truncated: rows.length < all.length };
  };

  say({ ready: true });
  for await (const line of require("node:readline").createInterface({ input: process.stdin })) {
    say(await ask(JSON.parse(line)).catch(wrong));
  }
  await db.close();
})().catch((error) => {
  console.error(error?.message ?? error);
  process.exit(1);
});
