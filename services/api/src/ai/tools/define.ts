// What a tool of the AI is. rigo-api tells the AI about them, and has them called.

export interface ToolCall {
  sessionId: string;
  toolCallId: string;
  toolName: string;
  arguments: unknown;
}

type Handler<T> = (args: T, call: ToolCall) => Promise<unknown> | unknown;

export interface Tool<T = any> {
  name: string;
  description?: string;
  /** A JSON schema. */
  parameters?: Record<string, unknown>;
  handler: Handler<T>;
  /** Takes the place of a tool that the runtime has under this name. */
  overridesBuiltInTool?: boolean;
  skipPermission?: boolean;
}

export function defineTool<T = any>(name: string, config: Omit<Tool<T>, "name">): Tool<T> {
  return { name, ...config };
}
