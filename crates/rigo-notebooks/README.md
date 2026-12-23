# rigo-notebooks

An MCP server for [Google NotebookLM](https://notebooklm.google.com): summaries of videos, questions
about notebooks, and infographics. NotebookLM has no public API, so it asks as its own page does, in a
Chrome with the Google cookies of each person. Google can change that page at any time.

```bash
cargo run -p rigo-notebooks              # http://127.0.0.1:3001
cargo run -p rigo-notebooks -- --stdio   # also over standard input and output
```

With `--stdio`, when the port is taken by one that runs already, messages are passed on to that one.
`--stdio <address>` only passes messages on. Doable does this for every tool call, and says who the user is
in `NOTEBOOKLM_USER`, which then replaces any `user_token`.

| Variable | Usual value | |
|---|---|---|
| `NOTEBOOKLM_PORT`, `NOTEBOOKLM_HOST` | `3001`, `127.0.0.1` | On other addresses than this machine, anyone who can reach it can use it: keep a proxy in front. |
| `NOTEBOOKLM_PUBLIC_URL` | `http://127.0.0.1:3001` | Where browsers reach it, for the addresses of pictures. |
| `NOTEBOOKLM_DATA_DIR` | `.doable-data/notebooklm` | Pictures, for a day. |

They may also be in `.env`. Chrome is looked for in the same places as by [rigo-mcp](../rigo-mcp/README.md).

## Signing in

The browser extension sends cookies to `POST /sync-cookies`, as `{ "cookies": [...], "user_token": "..." }`,
and listens at `GET /auth-events?user_token=...` to be told when new ones are needed. In Doable the token is
the id of the user, and the API passes both on. The extension is not in this repository. Without Doable,
`/register.html` makes a token.

A token is all that is needed to act as someone. Cookies are kept in memory for an hour and never saved.

## Files

- `src/limits.rs`: every bound.
- `src/people.rs`: who there is, with their cookies. `src/browser.rs`: their Chromes, five at most.
- `src/words.rs`: how Google writes. `src/work.rs`: what is done with notebooks. `src/jobs.rs`: infographics.
- `src/tools.rs`, `src/http.rs`, `src/pipe.rs`: the protocol and how it is reached.
- `tests/google.rs`: all of it with a real Chrome and a stand-in for Google.
- `tests/leak.rs`: memory stays flat, and no Chrome is left behind.
