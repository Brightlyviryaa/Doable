# Knowledge Base

## Tech Stack
- Frontend: React 19 + Vite 6 + TypeScript (strict)
- Styling: Tailwind CSS 4 (using @tailwindcss/vite plugin)
- UI Components: shadcn/ui pattern (add as needed)
- Icons: Lucide React
- Utilities: clsx + tailwind-merge via cn()

## File Structure
- `src/App.tsx` — Root component (default export)
- `src/main.tsx` — Entry point
- `src/lib/utils.ts` — Utility functions (cn, etc.)
- `src/components/` — Reusable components (create as needed)
- `src/hooks/` — Custom hooks (create as needed)

## Conventions
- Path alias: `@/` maps to `src/`
- CSS variables for theming (see index.css @theme section)
- shadcn/ui color system with HSL variables
- Tailwind v4: use `@import "tailwindcss"` (not @tailwind directives)
