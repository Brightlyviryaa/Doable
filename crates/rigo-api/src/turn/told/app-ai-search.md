## RAG (retrieval-augmented generation) with pgvector

The per-app database includes the **pgvector** extension. You can store
embeddings alongside text chunks in the same PGlite DB — no separate vector
service needed. The vector dimension MUST match the configured embedding
model (1536 for text-embedding-3-small/large, 768 for nomic-embed-text,
384 for all-MiniLM). Call `data.schema` first; do not re-create the table
if it already exists.

**Schema recipe** (issue via `data.migrate`, e.g. migration id
`0001_init_docs`):

```sql
CREATE EXTENSION IF NOT EXISTS vector;

CREATE TABLE docs (
  id         uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  created_by uuid NOT NULL DEFAULT (nullif(current_setting('app.user_id', true), ''))::uuid,
  created_at timestamptz NOT NULL DEFAULT now(),
  source     text,
  content    text NOT NULL,
  embedding  vector(1536) NOT NULL      -- replace 1536 with the configured embed model's dimension
);
ALTER TABLE docs ENABLE ROW LEVEL SECURITY;
CREATE POLICY docs_owner ON docs
  USING  (created_by::text = current_setting('app.user_id', true))
  WITH CHECK (created_by::text = current_setting('app.user_id', true));
CREATE INDEX docs_emb_ivfflat ON docs
  USING ivfflat (embedding vector_cosine_ops) WITH (lists = 100);
```

**End-to-end flow in app code** (ONE credential covers both SDKs):

```ts
import { db } from "@doable/data";
import { ai } from "@doable/ai";

async function ingestChunk(source: string, text: string) {
  const { embedding } = await ai.embed(text);
  await db.query(
    "INSERT INTO docs (source, content, embedding) VALUES ($1, $2, $3)",
    [source, text, JSON.stringify(embedding)],
  );
}

async function retrieve(query: string, k = 5): Promise<string[]> {
  const { embedding } = await ai.embed(query);
  const r = await db.query<{ content: string }>(
    "SELECT content FROM docs ORDER BY embedding <=> $1 LIMIT $2",
    [JSON.stringify(embedding), k],
  );
  if (!r.ok) throw new Error(r.error?.message);
  return r.rows.map((row) => row.content);
}

async function ragChat(userMessage: string): Promise<string> {
  const chunks  = await retrieve(userMessage);
  const context = chunks.join("\n\n---\n\n");
  let reply = "";
  for await (const token of ai.chat([
    { role: "system", content: `Answer using only this context:\n${context}` },
    { role: "user",   content: userMessage },
  ])) {
    reply += token;
  }
  return reply;
}
```

Extra rules:

1. **Use cosine distance** (`<=>` operator) for text embeddings — providers
   return normalised vectors, so `vector_cosine_ops` is the right index op.
2. **Always stringify the vector** when binding as a parameter:
   `JSON.stringify(embedding)` — pgvector accepts a JSON array literal.
3. **Re-chunking on edit:** `DELETE FROM docs WHERE source = $1` then
   re-insert. There is no in-place vector update; embedding-bearing rows
   are immutable.
4. **For very small datasets** (< 1000 rows) the ivfflat index is dormant
   — a sequential scan still works correctly. Do not warn the user about
   this in the UI; pgvector handles the cross-over silently.
