# Rust migration

RigoCode is a port of [Doable](https://github.com/doable-me/Doable) (MIT, © 2026 Doable Works LLC;
see `LICENSE` and `NOTICE.md`) from TypeScript to Rust. It moves one service at a time. A ported
service speaks the same protocol as the one it replaces, so the app keeps working at every step.

## Status

| Part | Lines of TypeScript | State |
|---|---:|---|
| `services/ws`, real-time collaboration | 2,100 | **Replaced** by `crates/rigo-ws`; the original is gone. |
| `doable-cli` | – | Was already Rust |
| `packages/dovault`, `packages/docore`, sandboxing | 11,600 | **Ported**: `crates/rigo-vault`, `crates/rigo-agent`. Both originals are gone. |
| `packages/shared`, `packages/db` | 12,400 | **Replaced**. `shared` keeps the types that the website uses, and `db` the migrations. |
| `services/api` | 107,200 | **Replaced** by `crates/rigo-api`, which answers every request. The folder keeps what is not code of ours: the npm packages of services, their list, migrations and templates. |
| `mcp-servers`: `{presentation,markdown,spreadsheet,pdf}-builder`, `image-generator` | 5,600 | **Replaced** by `crates/rigo-mcp`; the originals are gone. |
| `mcp-servers/notebooklm` | 4,800 | **Replaced** by `crates/rigo-notebooks`; the original is gone. |
| `apps/web` | 97,200 | Open decision, see below |

### Parts with no Rust equivalent

- **Integrations.** The code of 200 services is in `@activepieces/*` npm packages. `rigo-api` runs it in
  a Node process that it starts when a service is used, and ends after five minutes without work.
- **Generated apps.** Previews run Vite, npm and Node, because the apps users build are JavaScript.
  Rust can supervise those processes but not replace them.
- **PGlite**, the database of apps, is WebAssembly made for Node, which runs it.
- **Web UI.** React 19, Next.js and Monaco. A Rust UI (Leptos, Dioxus) would be a rewrite, and
  Monaco stays JavaScript either way.

## Memory rules

Every crate follows these. `clippy.toml` rejects unbounded channels and `Box::leak`.

1. **Anything that can grow has a limit** in the crate's `limits.rs`, and code that enforces it.
2. **Queues are bounded.** When one is full, slow the sender, drop the item, or disconnect the
   reader. Never let it grow.
3. **Cleanup happens in `Drop`,** so errors, panics and cancelled tasks release what they held.
4. **Everything that waits has a timeout.**
5. **Each service has a leak test** that runs repeated rounds of real traffic and requires memory to
   return to where it was. That of `rigo-api` reads 1,456 addresses and has turns with the AI, ten times.

One thing still grows by design: while people stay in a room, its Yjs document keeps a small record
for each editing session, which every Yjs implementation needs. It is freed when the room has been
empty for 30 seconds, and capped at 16 MB.

## `rigo-mcp`

One program with the builtin MCP Apps, see [its README](../crates/rigo-mcp/README.md). At startup the
API points connectors saved with the old JavaScript paths at it. It finds the program in
`RIGO_MCP_BIN`, `target/release`, `target/debug` or `/usr/local/bin`.

Differences from the originals:

- Text inside a card's script can no longer end that script (`</script>` in a topic did).
- Requests, rows, Chrome's messages and waiting times are limited. Nothing was before.
- Chrome is driven over pipes, not a network port, stops when idle, and leaves no files behind.
- `render_pptx`, marked legacy, is gone. It ran JavaScript written by the AI. `render_deck` and
  `build_deck` take a description instead.
- A "stat" slide shows the number in its first point. The original showed a random percentage.
- PowerPoint files are compressed, about a sixth of the size, and accept colors such as `#fff`.
- `image` has the Gemini and Imagen models only. The code for Replicate and OpenAI was not in use.

## `rigo-notebooks`

The MCP server of Google NotebookLM, see [its README](../crates/rigo-notebooks/README.md). Connectors
saved with the old path are pointed at it when the API starts.

Differences from the original:

- `/proxy-image` is gone. It sent someone's Google cookies to any address it was given.
- It listens on this machine only and turns away other websites. The original was open to every network
  and every website, and listed its users to anyone.
- Doable says who uses a tool. Before, whoever wrote another `user_token` used the notebooks of someone
  else. `/sync-cookies` still trusts the token that the extension sends, so tokens are to be kept secret.
- A request to sign in again only goes to the person it is for, not to every connected browser.
- Cookies are kept in memory, for an hour, and only those of Google. They were in readable files.
- An infographic belongs to who asked for it, "make a new one" makes a new one, and one that takes longer
  than ten minutes is not forgotten.
- One server has the Chromes, five at most, which stop when idle. Every tool call could start its own.
- Gone with their reasons: the sign-in window (`npm run setup`), the tools `sync_cookies` and `ping`, the
  old SSE and WebSocket transports, `/view` and `/admin/users`.

## `rigo-api`

Answers every request, see [its README](../crates/rigo-api/README.md) for how to run it.

Differences from the original:

- The token issued before the MFA step no longer opens anything. It was accepted as
  an access token, so a password alone was enough for five minutes.
- Team chat and design comments need access to the project. Anyone signed in could read, write and
  delete them in every project.
- The position of a design comment is a percentage up to 100, as the editor sends it. The original
  refused more than 1, so that nearly all comments were lost.
- The internal routes with which the WebSocket server saves chat and comments work. Another router
  asked them for a user's token, so nothing was saved.
- Environment variables, rules and environments can only be changed through the workspace or project
  they belong to. Being a member of any workspace was enough to change those of every other, given
  their id. Environments can be read by the workspaces that apply them, and by all when published as a
  template; a copy of one leaves out connectors of other workspaces, which hold credentials.
- Environments no longer list the encrypted credentials of their connectors.
- The default actions of the sandbox of a workspace can be saved. The original always answered 500.
- Statistics of AI usage are added up by Postgres. The original read every request of a user into
  memory for the summary.
- Decisions about a listing of the marketplace change its status and the log together or not at all.
- Traces of the AI need access to the project. The original showed those of any project to anyone signed in.
- Viewers get a 403 when they try to make or change an API key, where the database refused with a 500.
- An invite to a workspace never lowers a role. An owner who opened a link for viewers became a viewer.
  Admins cannot remove someone with the role of owner.
- Visits: events sent together keep their data as an object, so that they show up under their name. How
  long a page was open is only changed for the project that reports it. Paths and sources are sorted by
  number, where the original put 5 before 18, and browsers nobody could name are counted once.
- The marketplace shows drafts, and listings that were taken down, only to who made them and to admins;
  publishing again does not bring one back that was taken down. The page of a listing no longer has the
  addresses, arguments and encrypted credentials of its connectors: anyone could read them.
- Listings that only have knowledge files can be found and installed. The original counted another table.
- An environment can only be exported by a workspace that may read it, and the environment of a project
  only be seen or changed by those with access to the project. Being signed in was enough.
- Importing a file or a repository works from the marketplace's page, which asked for a path that did
  not exist. From GitHub, the original looked for the files outside of the repository's folder and
  always made an empty environment. Imports are bounded in size, unpacked size and number at a time.
- What is featured is read from the tables. The views that the original refreshed every five minutes are gone.
- Viewers cannot share a project. A remix leaves out `.env` files, which the original gave to anyone,
  and goes into a workspace where the user can edit.
- `DOABLE_PROJECTS_DIR` is `services/api/projects` when it is not set, and `DOABLE_THUMBNAILS_DIR`
  `services/api/thumbnails`.
- A purchase of credits counts once, and only when it is paid. The original added the credits again
  each time that Stripe repeated its message, and also before the money arrived. A plan starts when its
  first payment succeeds. When an event cannot be saved, Stripe is told so and sends it again.
- Events of Stripe are refused without `STRIPE_WEBHOOK_SECRET`; anyone can sign with an empty one.
- Going back to the free plan without Stripe also changes the credits. Purchases are listed: the
  original read them from a table that never existed. Invoices are only in Stripe's portal.
- Adding or checking a custom domain needs membership of the project's workspace; being signed in was
  enough. Changed limits of plans count here too.
- With the first custom domain, sites under `DOABLE_DOMAIN` stay up. The original wrote an expression
  for Caddy that matched none of them.
- An AI provider or Copilot account can only be chosen in its own workspace. Any id worked, and with
  it the key of another workspace. Defaults that a request does not mention stay; "enforced" was lost.
- Being unable to reach GitHub does not make a Copilot account invalid, and an invalid one can be
  checked again. A provider that redirects to another server does not take the key there.
- Copying a provider to a workspace never overwrites a personal account, and keeps its preset.
- The Copilot runtime is inside `rigo-api`, which makes the program about 100 MB larger.
- Versions and security scans need access to the project, and restoring needs the right to edit it.
  Anyone signed in could do both to any project.
- Restoring a version also removes files that were added later, after committing what was not yet
  committed. Commits are numbered from the first one, and comparing two shows their contents.
- What the AI is told about a project (its context files) needs access to the project, and changing it
  the right to edit. Anyone signed in could do both. After a change the AI begins a new session; it
  went on with the old text before.
- A project made from a template is there at once. What it needs is installed when it is opened.
- Saving a project as a template leaves out `.env` files.
- Templates are files in `services/api/templates`, not strings in TypeScript.
- Snapshots leave out `.env` files and what is not text, which came back damaged.
- A scan reports what `npm audit` finds; it was thrown away whenever there was something. Secrets
  are shortened in its results. Programs that run in a project do not get the secrets of the API.
- Someone with a second factor always needs it. When the database could not say, the original let them in.
  A code of the app works once, and so does a recovery code when it is sent twice at the same time. Codes
  are also counted per account. A factor that is in use has to be disabled before a new one is set up.
- A refresh token works once, also for two requests at once. Someone who was rejected cannot renew theirs.
- A link for a new password works once, and the other links to the same account end with it.
- Signing in with GitHub or Google starts and ends in the same browser, which a cookie proves. A link
  could sign someone in to the account of the one who made it. An address counts only when the service
  has checked it. When the database is down, nobody gets a token made of Google's answer.
- Repositories of GitHub are connected to the signed-in user who asked: the website asks for the address
  with `POST /github/connect` and finishes at `/connect/github`. The original took the user from the
  address, so anyone could put their GitHub account in someone else's place. `/auth/github/repo/start`,
  which nothing used, is gone. Tokens of GitHub are no longer in addresses that servers log.
- `/auth/me` of a deleted account is a 401, not an account made up from the token.
- A new workspace only copies an environment that its maker can see.
- `RATE_LIMIT_DISABLED` is refused in production. Limits of signing in are per instance.
- The limit on calls of a project's connectors, and its list of allowed models, have an effect. The
  original saved them as text, could not read them back and allowed everything. A migration repairs them.
- A copy of a project has its files, without `.env`; it was empty. Its usage stays in the statistics when
  it is deleted, where a part could be lost.
- A project or a setting can only name a folder or AI provider of its own workspace. Viewers can neither
  move a project nor remove people from it, and only owners and admins make someone else one.
- Projects that someone once opened by a link leave their list when the link is closed.
- The CSV file with the usage of AI writes times as ISO 8601, and no text that a spreadsheet would run.
- A file that is made in the editor is written to disk. The original kept it in memory, without a limit,
  where no other route found it. Viewers can read files and plans, not change them.
- What a person saves in the editor is saved as it is. The original corrected or refused some of it with
  rules for what the AI writes, which still hold for the AI.
- A download of a project has its pictures and fonts intact. The original broke all that is not text.
- Changing a plan changes all its steps or none.
- The setup: the switch for approving signups and the keys for signing in with Google have an effect. The
  original saved them where nothing looked. That is still so for the keys of Stripe, which must be in the
  environment. A provider for embeddings does not replace one that also answers chats.
- The audit of conversations shows what was said last, where the original showed the text that sorts last, and
  also records it when an admin reads a conversation of someone who is gone. A conversation shows its last 5,000
  messages.
- Viewers cannot restart the server of a project, or change which hosts it may reach.
- GitHub: viewers can no longer push, pull or connect. A repository that is not empty is not replaced
  when a project is connected to it; that takes a push with `force`. A pull with conflicts says which files
  and changes nothing, where the original left the project half merged; so `abort-merge` is gone. `resolve`
  works in the folder of the project, not in any that the request names. The token is in no file of a
  project, and settings of git that start programs are dropped from projects. A webhook only makes the
  server look at GitHub. Someone who did not connect the project uses their own GitHub account. An import
  uses the usual branch of the repository. The routes are only below `/projects/{id}/github`.
- Connecting a service ends on the website, `/connect/integration`, for the signed-in user who asked. The
  original kept who asked in an address that was not signed (for Supabase), so that a link could connect a
  service to the account or workspace of someone else. The addresses to register at services stay the same.
- Someone who may only look at a project can no longer connect services to it, nor make a project at
  Supabase for it, and a project has to be of the workspace that is given. Only admins of the platform see
  the OAuth apps of all workspaces, and an admin of a workspace cannot make one that applies to everyone.
  Which services a workspace uses is only told to its members.
- New keys of an OAuth app replace the old ones, which the original went on using. Connecting again
  replaces what the user had connected. Which Supabase project is connected was saved as text, so that
  tools did not find it (migration 106 repairs that).
- The Supabase dialog could be sent migrations and functions to run, which nothing did; that is gone.
- `/xray/*` is for admins of the platform. The list of services is a data file,
  `services/api/registry.json`.
- As in the original, the keys that admins of the platform save for services with a secret are not used
  by anything yet.
- Only admins change the MCP servers of a workspace, only those who can edit a project its servers, and only
  the user their own, which nobody else sees any more. In the original every member could send the
  credentials of a server elsewhere by changing its address, and set the environment of the programs that
  come with the platform; answers had the encrypted credentials in them. A user could name the database of
  another project as a server.
- In production, MCP servers in the same network cannot be tried or signed in to, also if a public name
  leads there, unless `DOABLE_MCP_ALLOW_PRIVATE=true`. The original looked only at the address, and only
  when searching. Keys are not sent on to another host.
- Servers with server-sent events (`http_sse`) work; the original waited for the end of a stream that has
  none. A changed `authType` is saved. Access is renewed by one request at a time.
- Signing in to an MCP server ends on the website, `/connect/server`, for the user who asked. Someone who is
  not an admin gets the server for themselves, not for the workspace.
- Apps and widgets in the chat can only call MCP servers of their workspace, of their project and of the user
  who opened them. They could also call the personal ones of other members, and those of other projects.
- Keys and tokens of a deleted project stop working. An allowlist of actions that cannot be read allows
  nothing, where it allowed everything.
- Pictures that NotebookLM makes are only fetched from its own server, and only saved for who can edit the
  project. A tool could name any address, also inside of the network.
- An app opens a new session with an MCP server for each call; the original kept them.
- The AI inside of apps: what a model thinks is left out while it answers, also when a tag comes in parts, and
  an answer with a link such as `[plan](...)` is not cut off there. Failed calls to a service count for the
  budget once something was said, and those that nobody waited for too. Without a provider the original asked
  OpenAI without a key; now it says that there is none. Errors 429 of Gemini are passed on at once.
- Of two people who sign up to an app first and at the same time, one owns it. Signing in to an app can be
  tried 10 times in 15 minutes for an account and an address. Accounts are deleted with their project.
- The database of an app is still PGlite, in a program of its own for each project, which `rigo-api` starts and checks
  the queries of (`crates/rigo-api/src/database`). It runs as the user of the project, may only open its own files and
  starts no other programs. Rows
  with numbers above 2^53 have them as text, where the original waited until it gave up. An app cannot ask for
  more rows or more time than the settings of the server allow.
- Visitors of an app cannot get around the rules of its tables. In the original, one query could turn the rules off or
  ask as somebody else, with `set_config` and `query_to_xml`, and so read the rows of everybody.
- A query that takes too long is stopped by starting the database again. It blocked the others until it ended.
- Only those who can change a project can publish it or take it down, and only its members see its deployments
  and their logs; in the original, anyone signed in could do all of that to any project. Two people cannot
  publish at the same moment, also not with the stream.
- A deployment whose server stopped counts as failed at once, not after 30 minutes. Going back to a version
  publishes the files of now, as before, but the old one only counts as replaced once that worked.
- Taking a site down, or deleting its project, also stops its server and removes its route and files. The
  original left the servers running, and everything when a project was deleted.
- A build and the installs before it do not see the secrets of the server, and npm runs no scripts of packages. What
  the project wrote into the output of its build cannot bring files from outside of its folder to visitors: links
  are left out, or kept only when they stay inside. The log of a build, the log of a server and the size of a site
  have limits, and the log leaves out secrets.
- New files take the place of the old ones at once, not file by file. A new server that does not start leaves the old
  one running. In the original, publishing again removed the file with the number of the old server, which then went on
  answering with the old version on the same port.
- Published servers run as the user of their project, not as the user of the API, with or without systemd. Their unit
  has the name of the address of the site. The original used the short name of the project, which two workspaces can
  both have, so one could take the place of the other. They also get the variables of the project now.
- A server that ends or does not answer is started again, up to five times, and works again after the API or the
  computer started again. The original stopped sites half an hour after they were published, as nothing said that they
  were used, and lost the way to them whenever Caddy read its file again.
- A project with a server has only one. Publishing its preview while the site is live is refused; before, the
  preview silently took the place of the site.
- Next.js projects need `output: "standalone"` (new ones have it) or `output: "export"`. Publishing says so.
- `.env.production.local`, which the API wrote for Vite, is removed: the build gets the variables directly, so those
  of a service that is not connected any more do not stay.
- The folder of a project cannot be read by the users of other projects.
- Domains of their own find the files of a site also when `PUBLISH_SUBDOMAIN_PREFIX` is set.
- Only those who can change a project can stop or restart its preview or have a new picture made of it. Anyone
  signed in could have pictures made of any project. A picture of the page that says that the preview starts no
  longer counts as one of the project, and only one search for missing pictures runs at a time.
- The speed audit follows no redirect to another server, and stops reading what is too large.
- Levels of traces for one user, workspace or route count at once. In the original they counted once somebody
  looked at the list, or at the next start.
- Only those who may use a connection can try it, as the answer can name the account behind it. The address of a
  Supabase project must not lead into the network of the server, as for MCP servers (`DOABLE_MCP_ALLOW_PRIVATE`).
- The visual editor changes only classes for the same property: a new font size used to remove color and alignment, and
  a new color left the old one in place. What appears on hover stays. A text of which only a part was found, or that
  stands next to a value such as `{name}`, is no longer overwritten as a whole, and what is typed cannot become code.
  A change that would break the file is refused. Viewers cannot save.
- A new project whose saved files are incomplete gets the rest from the empty template instead of an error.
- Files that the AI made in a chat are on disk (`DATA_DIR/artifacts`) for a day, not in memory for an hour.
- The build panel now gets its events: it asked an address that did not exist, without a token.
- Viewers can read a conversation, but no longer clear it for everyone, nor put messages in its queue, which holds 100.
  A cleared conversation is not taken up again after a restart. `chat/history?all=true` has the last 2000 messages.
- Suggestions come from what the workspace uses when it chose nothing else, also from its own provider, and the
  sessions that made them are deleted. `ai/models` shows the models of an account only to those who may use it.
- A turn of the AI runs in Rust. Browsers only follow a turn: they can leave and come back (`chat/stream-resume`), and it is stopped by `chat/abort`, after two hours, or when the
  server stops. What a turn shows is kept for a minute after it, at most 8 MB.
- One turn runs in a project at a time; another message gets a 409 instead of running over it. 64 run at once.
- Messages, stopping, answers to questions, live traces and following a turn need access to the project; viewers can
  only follow. Providers and accounts named in a message must be ones that the user may use, and an address of a
  server in it is ignored.
- Each tool call is shown once, and as failed when it failed; the original showed most calls two or three times, and
  "Done" for errors. Usage counts each call once, and also counts repairs.
- A visual edit can be the first message of a project. The conversation with the AI is deleted from disk when the
  chat is cleared or the project deleted, and files attached to a message when its turn ends.
- A widget is shown only in the chat whose turn made it.
- The AI is told only about MCP servers of the workspace, of the project and of the user who asks, and no longer about
  personal ones of others and those of other projects.
- Attached documents are read by a process of its own (`rigo-api apart`) with at most 1 GB and 30 seconds, so a bad file
  cannot stop the server. So is code that is checked or changed, which could be nested too deeply. PowerPoint files are read too. Sheets become the same CSV, with dates as `2026-01-02`.
- `/name` at the start of a message has the AI use that skill; before, the name was only removed. A message that begins
  with something else after a slash stays as it is.
- The skills of Doable are a part of `rigo-api` (`crates/rigo-api/skills`). Others can be put in `skills/own` in `DATA_DIR`,
  and no longer in the source folder. `DOABLE_SKILLS_DIR` is still possible.
- The AI adds packages by their names at npm only: no addresses, folders, options or commands. npm runs without a shell,
  without the secrets in the environment of the server, and at most 30 packages at once.
- The AI may not write `.npmrc`, and all variants of the settings of Vite, PostCSS, Tailwind and Next.js are locked in
  every project.
- The AI's tools are in Rust. The same rules hold for the MCP servers that it
  uses as for trying them out, also about private networks. A server is asked for its tools at most every ten
  minutes, or when it was changed, and only connected to when a tool of it is used; one call to it runs at a time.
- Commands of the AI run in the sandbox of `rigo-vault`. What such a program starts ends with it. The audit says which
  layers there were, and no longer names ones that were only planned; what is not enforced here is said at the
  start. A server with `DOABLE_HARDENING_LEVEL` `staging` or `prod` does not start without a sandbox that hides its files.
- When a tool needs a service that is not connected, the chat offers to connect it. That never reached the browser.
- The AI is told the choices of a field also when a service names them itself. It no longer gets a record of the call
  with each answer (`_mcpTrace`). An environment that names MCP servers does not take away the database of the app.
- Whether tables at Supabase exist is asked each time, no longer kept for 15 seconds.
- When the preview is checked, all files in `src` are looked at. The original left them out in most projects, as it did
  not know the address that Vite gives to the first file.
- Without systemd, the list of running projects says what the database knows.
- A folder cannot be moved into one of its own subfolders.
- Bodies are limited to 1 MB on most routes, and to 8 MB for skills and their files. Malformed JSON always gets a JSON answer.
- With `RATE_LIMIT_MAX` set, requests are counted in memory, also when `REDIS_URL` is set.
- The servers of previews are started, watched and stopped here. One that fails is not tried again for 3 seconds;
  every request started it again before.
- What a preview needs is installed without running scripts of its packages, and npm does not see the secrets of
  the server. Both happened outside of any sandbox.
- A new project does not get the npm package `path` any more. It was installed because `vite.config.ts` uses the
  module of Node with that name.
- The user of a stopped project is not given to another one while files belong to it.
- When the server runs as root, commands of the AI run as the user of the project, who owns the files since the first
  preview.
- `/preview/<id>` without a slash at the end leads to the page of a Vite project. Vite answered with an explanation.
- Failed starts of previews are in the log and in the events of the project, not in a trace.
- Projects with Next.js no longer get the Babel plugin for the visual editor: with it, Next.js 15 answers every page
  with an error. Click-to-edit does not work in them, as before.
- Pictures of previews are taken by `crates/rigo-chrome`, which also prints the PDFs of `rigo-mcp`. At most two
  browsers run at once, and they end after three minutes without work. It finds Chrome through
  `PUPPETEER_EXECUTABLE_PATH`, `PUPPETEER_CACHE_DIR` or the system. `pnpm install` no longer downloads one: without any,
  run `npx @puppeteer/browsers install chrome@stable --path ~/.cache/puppeteer`.
- The code of services runs in a program that sees none of the secrets of the server and no files but the npm
  packages, starts no other programs, and reaches no server in the same network (`DOABLE_MCP_ALLOW_PRIVATE`). The
  original ran it inside of the API. `duckdb` cannot be used for that reason: it opens files of the server.
- Access to a service is renewed five minutes before it ends. The original only wrote into its log that it should be.
- What a service keeps for a workspace, a file it makes and the access of another connection are asked of `rigo-api`.
- When a key of a service is saved, the code of that service tries it, if it can. The original looked for that code
  in the wrong place, so that it never ran.
- For about 65 services the list names another way to sign in than their code wants (`authType`), as in the original.
  They can be connected but not used until the list is corrected.
- Making text of speech does not leave the recording in `/tmp`.
- `/xray/spans` is gone, as nothing wrote what it showed. Bodies of requests are shortened and without secrets.
- Traces have a span for the request and one for each use of a service, but none for each query of the database.
- `rigo-api` does not start without `DOABLE_KEK`, as before.
- There is no server in Node any more, so `/internal/*` is gone and `rigo-api` takes no command after `--`.

The Railway, Render, Fly and Kubernetes templates use the images of upstream Doable, and their
commands with them. With images built from this repository, migrate with
`rigo-api migrate /app/packages/db/migrations /app/services/api/src/db/migrations` and leave the
image's own start command.

## `rigo-ws`

```bash
cargo run --release -p rigo-ws
```

It reads the same variables as the original (`DATABASE_URL`, `JWT_SECRET`, `INTERNAL_SECRET`,
`WS_PORT`, `API_URL`, …), from the environment or the repository's `.env`. Set
`DOABLE_PROJECTS_DIR` to the directory the API uses; the default is `projects` under the current
directory. New, optional: `WS_MAX_CONNECTIONS` (10000), `WS_ROOM_GRACE_SECS` (30), `PGSSLROOTCERT`.

`GET /internal/stats` (with `X-Internal-Secret`) reports connections, rooms, files and queued bytes.

### Deliberate differences from the original

- A client that cannot keep up is disconnected and resyncs. The original buffered without limit.
- Connections that stop answering pings are closed after 90 seconds.
- Tokens issued before the MFA step no longer open a connection.
- Viewers, of the workspace or the project, can follow, chat and comment, but not edit. The original
  let them change files.
- `.git`, `.env`, `node_modules` and `dist` are closed to the shared editor, as they are in the API.
- Only files whose text changed are written. The original rewrote every open file on any edit, which
  could undo changes made on disk. Binary files are refused rather than corrupted.
- Paths that leave the project through a symlink are refused.
- AI edits broadcast the change, not the whole document.
- `replaceAll` no longer replaces inside its own replacement (`\n` to `\r\n` gave `\r\r\n`).
- Unsaved edits are written on shutdown.
- A database certificate is verified whenever TLS is used. The original accepted any with
  `sslmode=require`.
- Limits are new: 8 MB per message, 4 MB per file, 512 files per room, 64 KB per chat message.

### Tests

```bash
TEST_DATABASE_URL=postgres://user@localhost/postgres cargo test   # with pgvector, for rigo-api
```

Published images named `ghcr.io/doable-me/doable-ws` are the project this one was forked from, and
still contain the TypeScript server. `docker-compose.prod.yml` and the files in
`deployment/platforms` point at them; build and publish your own image, and change the name there,
before deploying with those.

The live tests need `npm install` in `crates/rigo-ws/tests/live`, a Postgres with `crates/rigo-ws/tests/live/schema.sql` loaded, and
`DATABASE_URL` pointing at it:

- `node crates/rigo-ws/tests/live/parity.mjs` runs one scenario and compares every message with
  what the TypeScript server answered, recorded in `expected.json`.
- `node crates/rigo-ws/tests/live/access.mjs` checks what viewers and members can do.
- `node crates/rigo-ws/tests/live/together.mjs` runs the WebSocket server with the API, and checks that
  chat and comments are saved. It needs a database made by `rigo-api migrate` instead, and empties it.
- `node crates/rigo-ws/tests/live/leak.mjs` checks memory over 3,200 sessions, a stalled client, a
  vanished one, and shutdown.
