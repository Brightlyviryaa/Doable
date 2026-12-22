import type { ProviderPreset } from "./provider-types";
import providers from "./providers.json" with { type: "json" };

/** rigo-api reads the same file. */
export const PROVIDER_CATALOG = providers as readonly ProviderPreset[];

/** O(1) lookup by provider ID */
export const PROVIDER_BY_ID = Object.fromEntries(
  PROVIDER_CATALOG.map((p) => [p.id, p]),
) as Record<string, ProviderPreset | undefined>;

/** Provider count for validation */
export const PROVIDER_COUNT = PROVIDER_CATALOG.length;
