# Admin panel

The relay's admin panel: Svelte 5, plain CSS and no other runtime dependencies than two small crypto libraries, which load only when
someone signs in with a private key. `bun run build` writes `dist/`, which the relay embeds when it is compiled.

    bun install
    bun run build
    bun run mock       # the built panel with made-up data on http://localhost:4000/admin/ (ROLE=viewer to try other roles)
    bun run dev        # live reload; needs a relay on http://127.0.0.1:3334, or RELAY=http://localhost:4000 for the mock
    bun run check      # types
    bun run test       # unit tests
    bun run smoke      # opens every page of the build in Chromium (needs Playwright); URL and NSEC point it at a real relay

- `src/pages`: one component per route, loaded on demand (`src/lib/nav.ts` lists them).
- `src/lib/settings.ts`: the texts and fields of the Settings page.
- `src/sw.js`: the service worker; the build fills in its file list.
- `src/assets/world.json`: outlines from Natural Earth (public domain), regenerated with `bun run map`. The font is B612 (OFL).

The panel never contacts another server unless someone turns on "Load pictures from other servers" or clicks a picture.
