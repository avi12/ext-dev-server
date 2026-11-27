# ext-dev-server

A Rust dev server for browser extensions. It builds the extension, opens it in an isolated, muted copy of your real browser profile, and on every save **hot swaps** the rebuild into the running browser: content scripts, styles, the background and icons change in place, and the page you are working on never reloads. The extension reloads only for a change it can't take any other way, such as a new permission.

It never touches the extension's source, its build config or the built manifest. Everything it does goes over the browser's own debugging protocol: CDP on Chrome, Edge and Opera, RDP on Firefox.

## Use it in an extension

```jsonc
// package.json
{
  "scripts": {
    "dev": "bun run devtool dev",
    "dev:edge": "bun run devtool dev --edge",
    "dev:opera": "bun run devtool dev --opera",
    "dev:firefox": "bun run devtool dev --firefox",
    "devtool": "cargo run --release --quiet --manifest-path node_modules/ext-dev-server/Cargo.toml --target-dir node_modules/.cache/ext-dev-server --bin devtool --"
  },
  "devDependencies": {
    "ext-dev-server": "github:avi12/ext-dev-server#v0.1.0"
  }
}
```

Needs Bun and a Rust toolchain. The first run compiles the server; later runs start at once.

A project with Rust tooling of its own links the same copy by path, so the version is pinned in one place:

```toml
# tools/Cargo.toml
[dependencies]
devtool = { path = "../node_modules/ext-dev-server/crates/devtool" }
```

## Configure it

Every setting is optional; a WXT project without the file works as is. Put `devserver.toml` at the project root:

```toml
start-url = "https://www.youtube.com/watch?v=aqz-KE-bpKQ"  # the page every dev browser opens on
output-directory = "build"                                 # WXT's outDir
output-template = "{browser}-mv3-development"              # WXT's outDirTemplate for one browser
watch = ["src", "wxt.config.ts", "package.json", "bun.lock"] # the .env cascade is always watched
chromium-args = ["--disable-features=Translate"]

[build]
command = ["bun", "run", "wxt", "build", "--mv3"]  # --browser <name> --mode development is appended
env = { MY_FLAG = "1" }

[ports]  # preferred CDP ports; the next free one is taken when busy
chrome = 9333
edge = 9336
opera = 9340

[theme]  # only read for a theme (a manifest `theme` key)
repaint = "native"  # or "reload": skip the repaint library on Chromium
```

Without `output-directory`, a build that writes elsewhere (a WXT `outDir` of its own) is found by the manifest it just wrote. In a monorepo, `--package <folder>` develops one workspace package (`devtool dev --package dark` for `packages/dark`): its own `devserver.toml` wins over the workspace's, and the workspace's other top-level folders are watched too.

`<BROWSER>_PATH` (e.g. `EDGE_PATH`) points at a browser installed somewhere unusual, `LANG` sets the browser's language, and each session logs to `.dev-logs/<browser>.log`. Add `user-profiles/` and `.dev-logs/` to the project's `.gitignore`.

## What swaps, per browser

| Output | Chrome, Edge, Opera | Firefox |
| --- | --- | --- |
| Content scripts (main and isolated world), CSS | Swapped into every open frame, and into pages that open later | Main world and CSS swapped (top frame); the isolated world reinstalls the add-on |
| Background | Swapped inside the running service worker | Reinstalls the add-on |
| Icons | Redrawn | Reinstalls the add-on |
| Manifest keys the browser never reads (version, description...) | Nothing to do | Nothing to do |
| Any other manifest change | Reloads the extension; open tabs are relinked | Reinstalls the add-on |

## Themes

A theme (a manifest `theme` key and its images, no code) repaints live on every rebuild, with no restart and no tab closing:

| Browser | How |
| --- | --- |
| Chrome, Edge | The theme is loaded again over the debugging pipe, which rebuilds its theme pack and repaints every window. On Windows (`repaint = "native"`, the default) a repaint library is then signalled inside the browser: it hands every window of that browser the notifications Windows sends on a system theme change, so the browser's own theme-change handling repaints. It calls no browser function by address, so it works on any build |
| Firefox | The add-on is installed again, which replaces the running theme in place |
| Opera | Refused up front: Opera can't apply extension themes |

The repaint library (`crates/theme-native`) is built on first use into the server's own target folder and loaded only into the browser process the server launched, confirmed by its process id and its dev profile in the system's process listing. Each load is a fresh copy under `user-profiles/theme-native/` named after a session token, and its events carry that token and the browser's process id, so nothing reaches another browser. A rebuilt library is swapped in by unloading the old copy (bounded wait) and loading a new one.

## Develop it

`bun install`, then `bun run test` and `bun run lint` (the house Rust rules from lint-config).
