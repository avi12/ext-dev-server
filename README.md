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
