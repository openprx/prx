# PRX Web Console v2

W0 is a SolidJS 2, TypeScript, Tailwind CSS 4 and Kobalte foundation. The overview reads gateway status, workspace cost and identity. All other workspace pages are placeholders.

Run `bun install`, `bun run check` and `bun run build`. `bun run dev` serves the frontend with `/api` proxied to the local gateway on port 8080. The production output is embedded by PRX from `dist/`.

The shell keeps open panels mounted, with Chat and Overview pinned. Theme and locale preferences are browser-local; authentication uses the gateway's same-origin cookie. No management mutations are implemented in W0.
