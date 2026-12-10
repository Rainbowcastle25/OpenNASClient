# ADR-0006: Desktop UI: Tauri 2 + Svelte 5

Status: Accepted (2026-12-06)

## Context
Both Svelte and React work well with Tauri 2. The UI is a thin layer over engine commands: dashboards, lists, forms, a gallery grid.

## Decision
Use Svelte 5 (runes) + Vite + TypeScript `strict`, without SvelteKit. A plain SPA is enough because Tauri needs no SSR or routing server. Use a small hand-written router or a store.

Reasons: smaller runtime and bundles, less boilerplate for a mostly forms-and-lists UI, fine-grained reactivity that suits progress updates, and lower memory use (a core principle). React's larger ecosystem isn't needed here because there are no heavy third-party UI widgets.

## Consequences
- Tests: Vitest + @testing-library/svelte for components. Typed Tauri command wrappers are generated or hand-written in one module (`src/lib/api.ts`).
- Package manager: npm (already installed, no extra tool). Use the lockfile with `npm ci` in CI.
