# rigo-api

The API of RigoCode, on its way from TypeScript to Rust. It answers the routes in `src/routes` and
passes every other request on to the Node API in `services/api`, which it starts and stops.

```bash
pnpm dev:api                                  # this program with the Node API behind it
cargo run -p rigo-api -- -- <command>         # the same, with your own command for Node
cargo run -p rigo-api -- migrate [folder...]  # update the database (pnpm db:migrate)
```

It reads the same variables as the Node API, from the environment or the repository's `.env`. It
listens on `API_HOST` and `API_PORT` (4000). Node listens on this machine only, on `API_NODE_PORT`
(`API_PORT` + 10000). New are `RIGO_MCP_BIN`, the program with the builtin tools, and
`DOABLE_MCP_ALLOW_PRIVATE=true`, which lets people add MCP servers in the same network in production.
What integrations make is in `DATA_DIR`, which is `services/api/data` when it is not set.

If either of the two stops, so does the other. `run-service.sh`, Docker or systemd then starts both.

## Moving a route

1. Add requests to `tests/cases.json`. Start the original, with `WS_INTERNAL_URL` at port 4998, and
   record its answers. **This deletes the contents of its database.**

   ```bash
   RECORD_URL=http://127.0.0.1:4000 TEST_DATABASE_URL=<its database> \
     cargo test -p rigo-api --test parity
   ```

   `ONLY=skills,rules` records only these groups. The others keep their answers, since their
   routes are not in Node any more. To reach Node without this program, start it in `services/api`
   with `API_NODE_PORT=4000 npx tsx src/index.ts`.

2. Write the route, add it to `src/routes/mod.rs`, and run the tests against a Postgres server with
   pgvector where they may create databases. They skip themselves without one, except in CI.

   ```bash
   TEST_DATABASE_URL=postgres://user@localhost/postgres cargo test -p rigo-api
   ```

3. Delete the original. Check that no other route relied on its `use("*", authMiddleware)`: in Hono
   that also guards routes which are added later under the same prefix.

Things that help:

- `db.rs` sends parameters as text and returns rows as JSON, as postgres.js did. It refuses `int8`
  and `numeric`; cast those in the query. Queries are `&'static str`, since each stays prepared.
- `zod.rs` checks input with the messages of zod 3.
- `http.rs` has the signed-in `User`, the `Internal` caller, `Json` bodies and the common headers.
