/**
 * The AI inside of the apps that users make is in
 * crates/rigo-api/src/routes/app_ai.rs. What it knows from documents is not yet.
 */

/** ON by default; set DOABLE_APP_AI_ENABLED=0 to disable. */
export const DOABLE_APP_AI_ENABLED: boolean =
  process.env.DOABLE_APP_AI_ENABLED !== "0";
