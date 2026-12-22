# Knowledge Base

## Tech Stack
- Frontend: React 19 + Vite 6 + TypeScript (strict)
- Styling: Tailwind CSS 3
- Icons: Lucide React
- Storage: localStorage for persistence

## Architecture
- `src/types.ts` — Todo and filter types
- `src/components/` — UI components (header, input, filters, list)
- State lifted to App component
- localStorage sync via useEffect

## Patterns
- Priority levels with color-coded left borders
- Inline editing with Enter/Escape keyboard support
- Filter pills (All / Active / Done)
- Due date with overdue highlighting
- Expandable input with priority + date controls
