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

entrypoints-directory = "src/entrypoints"  # where page sources live, as <name>/index.html or <name>.html

[pages]  # how the extension's own pages take a rebuild; a page not listed reloads
"popup.html" = "hot"       # swap changed Svelte components in place, keeping state
"options.html" = "reload"  # reload in place, keeping the scroll position (the default)
keep-alive = ["offscreen.html"]  # left alone unless its own output changed, then closed for the extension to recreate
```

### Extension pages

The popup, options, new tab, side panel, offscreen documents and every other HTML page of the build are found by reading the built HTML and following its scripts' imports, so a rebuild touches only the pages whose files changed, and never reloads the extension for them:

- A change to a page's stylesheets alone swaps them in place: the new `<link>` loads beside the old one, which is removed once it has
- Any other change reloads the page in place (`Page.reload` on its target, `location.reload()` in an iframe) and scrolls it back to where it was once it has loaded
- `hot` (Chromium, Svelte 5): every document holds the extension's own script requests (`Fetch`, one URL pattern), and a hot page's entry script is answered with a bundle of its source compiled with `hmr: true` by the project's own `svelte/compiler`. The bundle comes from the page's own origin, so `script-src 'self'` runs it, and nothing is written to the build. A changed component is recompiled and evaluated into the open page, linked to the very modules it already runs, and Svelte swaps it in place: every other component and module keeps its state. A change with no HMR boundary (a `.ts` module, a component's new import or a `<script module>` export) rebuilds the bundle and reloads the page. The compiler is one `bun -e` process whose program lives in Rust. It resolves `.wxt/tsconfig.json` path aliases, `#imports` and `import.meta.env`; WXT's auto-imports (globals with no import) are not resolved

`<BROWSER>_PATH` (e.g. `EDGE_PATH`) points at a browser installed somewhere unusual, `LANG` sets the browser's language, and each session logs to `.dev-logs/<browser>.log`. Add `user-profiles/` and `.dev-logs/` to the project's `.gitignore`.

## What swaps, per browser

| Output | Chrome, Edge, Opera | Firefox |
| --- | --- | --- |
| Content scripts (main and isolated world), CSS | Swapped into every open frame, and into pages that open later | Main world and CSS swapped (top frame); the isolated world reinstalls the add-on |
| Background | Swapped inside the running service worker | Reinstalls the add-on |
| Icons | Redrawn | Reinstalls the add-on |
| Extension pages (popup, options, side panel...) | Stylesheets swapped in place, otherwise reloaded in place keeping the scroll position, or `hot` | Pages open as tabs: stylesheets swapped or reloaded; `hot` reloads (RDP can't hold a page's requests), and the popup panel and sidebar are not reachable |
| Manifest keys the browser never reads (version, description...) | Nothing to do | Nothing to do |
| Any other manifest change | Reloads the extension; open tabs are relinked | Reinstalls the add-on |

## Develop it

`bun install`, then `bun run test` and `bun run lint` (the house Rust rules from lint-config).
