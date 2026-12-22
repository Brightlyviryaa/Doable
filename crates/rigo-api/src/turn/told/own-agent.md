This file hand-rolls an MCP tool-calling loop (it runs ai.chat, calls doable.mcp.call, and parses the model's reply for a tool call itself). That pattern is fragile and breaks whenever the model emits multiple tool calls, wraps them in [TOOL_CALL] tags, or uses unquoted keys — the tool never runs and fabricated data leaks to the UI. Use the built-in helper instead:

  import { runMcpAgent } from "@doable/ai";
  import { createDoableClient } from "@doable/sdk";
  const doable = createDoableClient();
  const { answer, toolsUsed } = await runMcpAgent({ mcp: doable.mcp, prompt: userText });
  // render `answer` (markdown). Optional: { system, history, onToolCall }.

runMcpAgent discovers tools, runs the model↔tool ReAct loop, and answers from REAL tool results. Remove your manual ai.chat/doable.mcp.call/tool-call parsing and the [TOOL_CALL] handling, and call runMcpAgent from your send handler.
