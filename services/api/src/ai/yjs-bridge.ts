/** Tells the people in a project something, through the WebSocket server. */

const WS_INTERNAL_URL = process.env.WS_INTERNAL_URL ?? "http://localhost:4001";
import { INTERNAL_SECRET } from "../lib/secrets.js";
// Timeout for all internal WS server calls — prevents tool hangs when WS is slow/down
const BRIDGE_TIMEOUT_MS = 5_000;

/**
 * Broadcast a message to all collaborators in a project room.
 */
export async function broadcastToRoom(
  projectId: string,
  message: Record<string, unknown>,
  excludeUserId?: string,
): Promise<void> {
  try {
    await fetch(`${WS_INTERNAL_URL}/internal/broadcast`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-Internal-Secret": INTERNAL_SECRET,
      },
      body: JSON.stringify({ projectId, message, excludeUserId }),
      signal: AbortSignal.timeout(BRIDGE_TIMEOUT_MS),
    });
  } catch {
    // Non-critical — broadcast failures shouldn't break the AI flow
  }
}
