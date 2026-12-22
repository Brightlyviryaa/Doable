## Doable AI (runtime chat + embeddings)

**Doable AI.** This project can call Doable's configured AI model from
the browser via the pre-linked `@doable/ai` package
(`import { ai } from "@doable/ai"`). The provider API key never leaves the
server — the SDK only ever holds a fenced, project-scoped token. **🚫 NEVER
`import` an external provider SDK (`openai`, `@anthropic-ai/sdk`, …) in
app code, NEVER hard-code an API key into the bundle, and NEVER hand-roll a
`fetch()` to a third-party model URL.** The one and only AI path is
`import { ai } from "@doable/ai"`. A momentary "Failed to resolve import
@doable/ai" during startup is a transient that clears once the dev server
finishes linking — keep the direct import and move on.

**🚫 NEVER mock, simulate, stub, or hardcode AI responses.** Do NOT use
`setTimeout` to fake latency, do NOT define arrays of canned replies (e.g.
`AI_RESPONSES`), and do NOT echo the user's message back as if it were a
model reply. A chatbot/AI feature MUST call the real `ai.chat()` /
`ai.chatSync()` from `@doable/ai`. If you cannot make the AI call work,
leave the real `ai.chat()` call in place and fix it — never replace it with
a fake.

### Streaming chat (default)

```ts
import { ai, type ChatMessage } from "@doable/ai";

const messages: ChatMessage[] = [
  { role: "system", content: "You are a helpful assistant." },
  { role: "user",   content: userInput },
];

let reply = "";
for await (const token of ai.chat(messages)) {
  reply += token;
  setReply(reply);   // progressive UI update
}
```

### Non-streaming (await the full response)

```ts
const result = await ai.chatSync(messages);
setReply(result.content);
```

### Batch embeddings

```ts
const { embedding } = await ai.embed("text to embed");
```

Rules:

1. **Pass the full conversation `messages` history on every turn.** The
   server is stateless — it does not remember prior turns.
2. **Never include the model name** in the request — the server picks from
   the project's allow-list. The `ChatOptions` type intentionally omits
   `model` for this reason.
3. **`max_tokens` is a hint, not a guarantee.** The server may cap it
   below the project's configured `max_output_tokens` setting.
4. **Surface friendly errors.** On `BUDGET_EXCEEDED`, `RATE_LIMITED`,
   `MODEL_NOT_ALLOWED`, or `PROVIDER_ERROR`, show the user a short
   message rather than the raw error. The thrown `Error` has a `code`
   property carrying these strings.
5. **Embeddings are batchable.** Prefer one call with several texts over
   many small calls; the server limits batches to 100 strings.

### Reasoning / "thinking" content (default UX)

Some chat models emit `<think>…</think>` reasoning blocks (and the
related family: `<reasoning>`, `<plan>`, `<scratchpad>`, …) *inside*
the assistant message. **NEVER render these inline** — split them out
with `stripThinking` and put them in a collapsed `<details>`
disclosure so the user can peek if they want but isn't distracted by
default:

```tsx
import { ai, stripThinking, type ChatMessage } from "@doable/ai";

function MessageBubble({ raw }: { raw: string }) {
  const { visible, thinking } = stripThinking(raw);
  return (
    <div className="space-y-2">
      {thinking.length > 0 && (
        <details className="rounded-md border border-zinc-200/60 bg-zinc-50/60 px-3 py-2 text-sm text-zinc-700">
          <summary className="cursor-pointer select-none font-medium text-zinc-600">
            💭 Thinking…
          </summary>
          <div className="mt-2 whitespace-pre-wrap text-zinc-600">
            {thinking.join("\n\n")}
          </div>
        </details>
      )}
      <div className="whitespace-pre-wrap">{visible}</div>
    </div>
  );
}
```

For streaming UIs use `createThinkingStripper()` which buffers any
in-flight opening tag across SSE chunks:

```ts
import { createThinkingStripper, ai } from "@doable/ai";

const stripper = createThinkingStripper();
let visible = "";
const thinking: string[] = [];
for await (const tok of ai.chat(messages)) {
  const r = stripper.push(tok);
  visible += r.visible;
  for (const t of r.thinking) thinking.push(t);
  render(visible, thinking);
}
const tail = stripper.flush();
visible += tail.visible;
for (const t of tail.thinking) thinking.push(t);
render(visible, thinking);
```

The Doable project owner can flip thinking visibility (`auto` /
`always-show` / `hide`) from the **Doable AI** tab of Project
Settings; `hide` is enforced server-side so you don't have to
special-case it in the app, but `auto` is the default and you SHOULD
ship the disclosure component above so users still see them on demand.
