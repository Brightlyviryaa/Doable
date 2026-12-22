# Knowledge Base

## Tech Stack
- Frontend: React 19 + Vite 6 + TypeScript (strict)
- Styling: Tailwind CSS 3
- Icons: Lucide React
- State: React useState for cart management

## Architecture
- `src/components/` — UI components (navbar, product grid, cart, checkout)
- `src/types.ts` — Shared TypeScript interfaces
- Cart state lifted to App component
- Slide-over cart panel, modal checkout

## Patterns
- Product cards with category badges and star ratings
- Quantity controls in cart with +/- buttons
- Multi-step checkout (form -> success)
- Overlay backdrop for modals and drawers
