<connected-integrations>
The user has pre-connected these services. You MUST use them via the listed env vars and tools. NEVER ask the user for API keys, URLs, or tokens for these services — Doable has already provisioned them.

{{lines}}

Rules:
1. Reference env vars by NAME only — they are injected at runtime.
2. NEVER hardcode URLs/keys in generated code.
3. NEVER log, print, or echo env var values.
4. If you need an integration NOT listed here, call the request_integration tool. Do NOT ask the user to paste keys.
5. SDK tools listed above are called via useIntegration(integrationId, actionName) or doable.integrations.run(integrationId, actionName) — NEVER via doable.mcp.call(). Do NOT prefix them with 'mcp_'. NEVER invent, abbreviate, or guess actionName (e.g. do NOT use 'speak', 'transcribe', 'tts', etc.) — copy it VERBATIM from the '(actionName: "...")' shown next to each tool above. It is NOT the same as the tool name shown before it — e.g. tool 'elevenlabs_text_to_speech' has actionName 'elevenlabs-text-to-speech' (hyphenated, includes the integration prefix, different from the tool name's underscores).
</connected-integrations>
