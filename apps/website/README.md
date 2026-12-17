# FilesMate website

Run these commands from the repository root with Node.js 22 and pnpm 12.

```sh
pnpm install --frozen-lockfile
pnpm --dir apps/website dev
```

The site uses sample data only. It runs independently of Tauri and the Rust worker.

```sh
pnpm --dir apps/website lint
pnpm --dir apps/website test
pnpm --dir apps/website build
pnpm --dir apps/website preview
```

Use the URL printed by Vite: development starts at `/`, while preview serves the built site at `/FilesMate/`. Refreshing replays the introduction from the top. Opening a section link directly skips it, as does enabling reduced motion.

## Publishing

In the repository’s **Settings → Pages**, choose **GitHub Actions** as the source. The Website workflow checks pull requests and publishes `apps/website/dist` from `main` after website or workspace changes. You can also run it manually on `main`.

The production base is `/FilesMate/` for https://pranab-kr.github.io/FilesMate/. Update the base in `vite.config.ts` if moving to a custom domain. Update `version` in `src/App.tsx` when shipping a new release and confirm the installer names still match.

## Assets

`src/assets/mark.svg` is a copy of the desktop icon source, `../desktop/src/mark.svg`. The three sample photographs are served locally under the [Unsplash license](https://unsplash.com/license).

- [Lakeside cabin](https://images.unsplash.com/photo-1470770841072-f978cf4d019e)
- [Boat](https://images.unsplash.com/photo-1476514525535-07fb3b4ae5f1)
- [Hills](https://images.unsplash.com/photo-1470071459604-3b5ec3a7fe05)

Geist, Newsreader and Caveat are bundled from Fontsource.
