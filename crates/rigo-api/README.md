# rigo-api

The API of RigoCode. It answers every request, and asks the Node program in `services/api`, which it
starts and stops, for what is not in Rust yet: the code of services, the databases of apps, builds and
pictures.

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
