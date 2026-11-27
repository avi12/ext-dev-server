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
    "dev:android": "bun run devtool dev --android",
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

[android]  # Firefox for Android, for `devtool dev --android`
package = "org.mozilla.firefox"                # the app: org.mozilla.firefox (release, the default), org.mozilla.firefox_beta, org.mozilla.fenix (Nightly)
start-url = "https://m.youtube.com"            # defaults to the start-url above
```

### Swapping an extension with no cleanup code

By default a new copy of a content script simply runs, and the extension retires its old copy itself (as WXT's content script context does). An extension that never cleans up after itself describes how to swap it under `[swap]`; every key is optional and the defaults are the plain swap:

```toml
[swap]
track-main-world = true      # the page's own world keeps a ledger of what each copy leaves running
order = "new-first"          # "old-first" (default): release the old copy, then run the new one
cleanup-selectors = ["[data-my-overlay]"]            # removed before the new copy runs
reload-tabs-for = ["content-scripts/main-world.js"]  # never run twice: reload the tab instead
rerun-after-background-swap = ["content-scripts/music.js"]  # run again once the background swaps
fire-installed-event = false # skip the onInstalled ("update") a background swap fires (default true)
injected-scripts = ["youtube-page.js"]  # scripts the extension injects itself (scripting.executeScript)
restore-globals = ["fetch", "XMLHttpRequest.prototype.open", "XMLHttpRequest.prototype.send", "history.pushState", "history.replaceState"]  # the default

[[swap.replay-events]]       # an event the script waits for that already fired in an open page
script = "content-scripts/document-worker.js"
target = "document"          # or "window"
type = "yt-navigate-finish"
```

- **The ledger.** Every world a copy runs in records, per copy, the event listeners it adds (on any target), its Mutation/Resize/Intersection/Performance observers, timers, intervals, animation frames and idle callbacks, broadcast channels, sockets and event sources, its extension event listeners and ports, and the globals in `restore-globals` it overwrites. A copy is told apart by the script URL of the code that called: the loaded copy runs from the extension's origin, each copy the server hands a page from its file tagged with the build (`file?ext-dev-build=<hash>`). Releasing a copy undoes all of it in one call, with no heap scan. Isolated worlds always keep one once the server has swapped into them; `track-main-world` (or `injected-scripts`) adds it to the page's own world from each document's first script on, so it also knows the copies the browser started
- **Order.** `new-first` runs the new copy first and releases the old one after, so what the old copy put on the page stays until it is replaced; releasing never removes DOM nodes. A global that both copies wrap is only restored in `old-first`. An isolated world the extension started itself, before any swap, has no ledger, so its first swap is always `old-first` (found by a scan)
- **Replayed events** are fired at the new copy's own listeners only (with the event's `target` set), including listeners it adds within five seconds, so the page's own handlers never see a second event. A world without a ledger gets the event dispatched for real
- **Injected scripts** are swapped into the frames whose ledger knows a copy of them, and each time the extension injects one again after a swap the latest build runs in its place, releasing the copies already there

On Firefox the web console reaches the top frame's page world only: the ledger (installed at the first swap, so the copy loaded before it is unknown and any add-on's calls count), `cleanup-selectors`, `replay-events` for main-world scripts, `reload-tabs-for` and `injected-scripts` work there; the isolated world and the background reinstall the add-on as before, so `order` applies to the main world, and `rerun-after-background-swap` and `fire-installed-event` have nothing to act on.

`<BROWSER>_PATH` (e.g. `EDGE_PATH`) points at a browser installed somewhere unusual, `LANG` sets the browser's language, and each session logs to `.dev-logs/<browser>.log`. Add `user-profiles/` and `.dev-logs/` to the project's `.gitignore`.

### Firefox for Android

`devtool dev --android` runs the extension in Firefox for Android on a phone or emulator. Turn on USB debugging on the device and **Settings > Remote debugging via USB** in Firefox. adb is found on `PATH`, else under `ANDROID_HOME`/`ANDROID_SDK_ROOT`, else in Android Studio's default SDK. With one device connected it is used; with several, pick one with `--android-serial <serial>` as `adb devices` lists it.

The app's own profile is used, nothing is cloned. For the session the server sets `media.volume_scale` to 0 (muted) and grants MV3 host access by default over RDP, and puts both back when it stops; a session that dies without stopping leaves the phone's Firefox muted until `media.volume_scale` is reset in `about:config`. Stopping the server leaves Firefox running, with the temporary add-on installed until Firefox restarts. The build is mirrored under `/data/local/tmp/devtool/<add-on id>/` (only changed files cross the cable) and each install is a fresh copy at a new path, since Firefox keeps serving what it first read from a path.

## What swaps, per browser

| Output | Chrome, Edge, Opera | Firefox, Firefox for Android |
| --- | --- | --- |
| Content scripts (main and isolated world), CSS | Swapped into every open frame, and into pages that open later | Main world and CSS swapped (top frame); the isolated world reinstalls the add-on |
| Background | Swapped inside the running service worker | Reinstalls the add-on |
| Icons | Redrawn | Reinstalls the add-on |
| Manifest keys the browser never reads (version, description...) | Nothing to do | Nothing to do |
| Any other manifest change | Reloads the extension; open tabs are relinked | Reinstalls the add-on |

## Develop it

`bun install`, then `bun run test` and `bun run lint` (the house Rust rules from lint-config).
