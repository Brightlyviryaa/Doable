# rigo-api

The API of RigoCode. It answers every request. Node is only needed as a tool: for the npm packages of
services (`src/actions`), the databases of apps (`src/database`), and the previews and builds of projects.

```bash
pnpm dev:api                                  # or: cargo run -p rigo-api
cargo run -p rigo-api -- migrate [folder...]  # update the database (pnpm db:migrate)
```

It reads the same variables as the original, from the environment or the repository's `.env`, and
listens on `API_HOST` and `API_PORT` (4000). `DOABLE_KEK` is needed (`openssl rand -base64 32`). New are
`RIGO_MCP_BIN` and `RIGO_NOTEBOOKS_BIN`, the programs with the builtin tools, and `DOABLE_MCP_ALLOW_PRIVATE=true`, which lets
MCP servers and services in the same network be used in production. What services make is in
`DATA_DIR`, which is `services/api/data` when it is not set.

## Tests

They need a Postgres server with pgvector where they may create databases, and skip themselves without
one, except in CI.

```bash
TEST_DATABASE_URL=postgres://user@localhost/postgres cargo test -p rigo-api
```

`tests/expected.json` has what the original answered to `tests/cases.json`. With `ONLY=<group>` and
`RECORD_URL` the answers of a running server are recorded instead. **That empties its database.**

Things that help:

- `db.rs` sends parameters as text and returns rows as JSON, as postgres.js did. It refuses `int8`
  and `numeric`; cast those in the query. Queries are `&'static str`, since each stays prepared.
- `zod.rs` checks input with the messages of zod 3.
- `http.rs` has the signed-in `User`, the `Internal` caller, `Json` bodies and the common headers.
