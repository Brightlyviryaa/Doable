# rigo-mcp

The MCP Apps that ship with every workspace, in one program that speaks the
[Model Context Protocol](https://modelcontextprotocol.io) over standard input and output:

```bash
cargo run -p rigo-mcp -- presentation     # or: markdown, spreadsheet, pdf, image
npx @modelcontextprotocol/inspector target/debug/rigo-mcp markdown
```

| App | Tools | Result |
|---|---|---|
| `presentation` | `create_presentation`, `build_deck`, `render_deck`, `render_web_slides`, `build_presentation` | Web slides and `.pptx` |
| `markdown` | `create_markdown`, `build_markdown` | Preview, `.md` and `.html` |
| `spreadsheet` | `create_spreadsheet`, `build_spreadsheet` | Preview, `.xlsx` and `.csv` |
| `pdf` | `create_pdf`, `build_pdf` | Preview, `.pdf` and `.html`. Needs Chrome |
| `image` | `generate_image` | A picture from Gemini. Needs `GEMINI_API_KEY`; not installed by default |

Each `create_…` tool answers with a card that sends a `BUILD_…` prompt back as a new user turn. The
AI writes the content and calls `build_…` once. The cards work in any MCP Apps host and follow its
light or dark theme.

Chrome is looked for in `PUPPETEER_EXECUTABLE_PATH`, in Puppeteer's cache (`PUPPETEER_CACHE_DIR` or
`~/.cache/puppeteer`), and on `PATH`. It starts with the first PDF, serves the ones after it, and
stops after 3 idle minutes or with the server.

- `src/limits.rs`: every bound.
- `assets/`: the cards, prompts and tool descriptions.
- `skills/`: writing guides for the AI's output, for developers. They are not read at runtime.
- `tests/parity.rs`: compares answers with those of the JavaScript servers this replaced.
  `tests/decks` has their PowerPoint files; the XML of every slide must be the same.
- `tests/leak.rs`: memory stays flat, and no Chrome is left behind.
