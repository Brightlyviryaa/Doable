# Knowledge Base

## Tech Stack
- Frontend: React 19 + Vite 6 + TypeScript (strict)
- Styling: Tailwind CSS 3
- Icons: Lucide React

## Architecture
- `src/data/posts.ts` — Post data and types
- `src/components/` — UI components (header, post list, post detail, sidebar)
- State-based navigation (no router)
- Category filtering via sidebar

## Patterns
- Article cards with metadata (category, read time, date)
- Markdown-like content rendering
- Category sidebar with counts
- Comment system with local state
- Newsletter signup widget
