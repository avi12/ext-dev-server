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
    "ext-dev-server": "github:avi12/ext-dev-server#v0.6.0"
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
output-template = "{browser}-mv{manifest-version}-development"  # WXT's outDirTemplate for one browser
watch = ["src", "wxt.config.ts", "package.json", "bun.lock"] # the .env cascade is always watched
chromium-args = ["--disable-features=Translate"]
edge-sign-in = false                                       # true lets the Edge dev browser sign in and sync; by default it can't
profiles-directory = "user-profiles"                       # the cloned dev profiles; e.g. "node_modules/.cache/ext-dev-server/profiles" keeps their locked files away from the build's watcher

entrypoints-directory = "src/entrypoints"  # where page sources live, as <name>/index.html or <name>.html

[build]
command = ["bun", "run", "wxt", "build", "--mv3"]  # --browser <name> --mode development is appended
env = { MY_FLAG = "1" }

[ports]  # preferred CDP ports; the next free one is taken when busy
chrome = 9333
edge = 9336
opera = 9340

[pages]  # how the extension's own pages take a rebuild; a page not listed reloads
"popup.html" = "hot"       # swap changed Svelte components in place, keeping state
"options.html" = "reload"  # reload in place, keeping the scroll position (the default)
keep-alive = ["offscreen.html"]  # left alone unless its own output changed, then closed for the extension to recreate

[android]  # Firefox for Android, for `devtool dev --android`
package = "org.mozilla.firefox"                # the app: org.mozilla.firefox (release, the default), org.mozilla.firefox_beta, org.mozilla.fenix (Nightly)
start-url = "https://m.youtube.com"            # defaults to the start-url above
```

Without `output-directory`, a build that writes elsewhere (a WXT `outDir` of its own) is found by the manifest it just wrote. In a monorepo, `--package <folder>` develops one workspace package (`devtool dev --package dark` for `packages/dark`): its own `devserver.toml` wins over the workspace's, and the workspace's other top-level folders are watched too.

### Your everyday browser

`devtool dev --attach` opens no browser. It builds, connects to the one you already use and hot swaps every rebuild into it, as the table under [What swaps](#what-swaps-per-browser) says. Nothing is launched, cloned or muted, no page is opened on `start-url`, and stopping the server leaves the browser running. Add `--edge`, `--opera` or `--firefox` as usual; themes are refused.

**Chrome, Edge, Opera**, once per browser:

1. Open `chrome://inspect/#remote-debugging` (`edge://...`, `opera://...`) and allow remote debugging (Chromium 144 or later)
2. Run `devtool dev --attach`, and allow the connection when the browser asks (it asks on every start)
3. The first time, the extensions page opens: turn on developer mode and **Load unpacked** the folder the log names. The server carries on as soon as it is there

On every start the server asks the running extension what it was loaded with. When its manifest, messages and background match the build just made, the build is swapped into the open tabs and nothing reloads, so their content scripts stay linked to the extension; otherwise the extension is reloaded once, and the open tabs get relayed content scripts (see [What swaps](#what-swaps-per-browser)). A later reload opens the extensions page in a background tab for a moment. `CHROME_USER_DATA_DIR` (`EDGE_...`, `OPERA_...`) names a user data folder other than the default. A store copy of the same extension runs beside the unpacked one, so switch it off.

**Firefox**: in `about:config` set `devtools.debugger.remote-enabled` to `true` and `devtools.debugger.prompt-connection` to `false`, then start Firefox with `-start-debugger-server 6000` (`FIREFOX_DEBUGGER_PORT` names another port). The server installs the build as a temporary add-on, which stands in for an installed copy of the same id until Firefox restarts.

A debugger connection can read and drive everything in the browser, signed-in pages included. Turn the setting off again when you are done.

### An extension built elsewhere

`devtool dev --extension <folder or zip>` builds nothing: it sideloads that extension and swaps in every change to it, as it would a rebuild. A zip is unpacked beside the dev profile (`user-profiles/<browser>-unpacked`), from its root or from the one folder everything in it was zipped in, and a newer zip is unpacked over it, only the changed files rewritten. It combines with `--attach` and every browser flag. Run it from outside the extension's folder: `--project-root` (the current folder by default) is where `devserver.toml`, the profiles and the logs live.

### Env files

Creating, editing or deleting one of the dotenv files a WXT development build reads rebuilds the extension and swaps in what changed (a manifest change reloads it). They sit in the project root (with `--package`, the package's), and the first one naming a variable wins:

`.env.development.<browser>.local`, `.env.development.<browser>`, `.env.<browser>.local`, `.env.<browser>`, `.env.development.local`, `.env.development`, `.env.local`, `.env`

A non-empty variable of the environment the dev server was started in wins over every file, as it does in WXT; the log names each one that does. The workspace root's files are not read by the build, so they are not watched. A project that points Vite's `envDir` elsewhere adds those files to `watch`. What the server took once at start (a browser binary, the source profile, the add-on id Firefox's profile was set up for) keeps its value, and the log asks for a restart when an edit changes it.

### Manifest version

The build command picks it; there is no separate setting. `{manifest-version}` in `output-template` follows the command:

| `[build] command` | Firefox, Firefox for Android | Chrome, Edge, Opera |
| --- | --- | --- |
| not set (`wxt build --mv3`) | 3 | 3 |
| `["bun", "run", "wxt", "build", "--mv2"]` | 2 | 2 (current Chrome and Edge don't load it) |
| `["bun", "run", "wxt", "build"]` (WXT's own choice) | 2 | 3 |
| your own script with neither flag | looked up as 3, else the folder the first build wrote | the same |

An `output-template` you set yourself is used as written, so give it `{manifest-version}` or the right number.

### Backgrounds

| | Manifest V2 | Manifest V3 |
| --- | --- | --- |
| Chromium | background page or scripts: not supported by the dev server | a service worker, optionally with an offscreen document; swapped in place |
| Firefox | `background.scripts` or `background.page`, persistent by default, an event page with `persistent: false` | `background.scripts` or `background.page`, always an event page; no service worker and no offscreen API |

A Chromium module service worker (`"type": "module"`) swaps like a classic one, on a change to it or to any module it imports: a service worker allows no `import()`, so the built modules are bundled into one script (with Bun) and that runs in the worker. When such a worker is stopped and starts again, the browser runs the modules it stored, which the dev server notices, reloading the extension once.

A background with top-level `let`, `const` or `class` can't declare them twice in one worker, so from then on each swapped copy runs inside a function: its own top-level functions and `var`s are not properties of `globalThis`. A rebuild that doesn't parse leaves the old copy running.

On Firefox a change to anything the background document runs ends that document and starts it again on the new files, without reinstalling the add-on (see [What a Firefox background swap keeps](#what-a-firefox-background-swap-keeps)). A suspended event page has no document to reach: sidecar `after` scripts say so, there are no `[resume]` jobs to read, and the `[jobs]` probe asks another of the extension's open pages, if there is one. Each time the server reaches a running event page it restarts its idle timer, as an event would, so a dev session's event page can live longer than a released one. Scripts registered with Manifest V2's `contentScripts.register` can't be listed, so they are not swapped: a rebuild of one reinstalls the add-on.

### Offscreen documents

A rebuilt offscreen page reloads in place like any other page. An extension reload closes the document, so on Chromium the dev server makes it again, with the address, reasons and justification the background passed to `offscreen.createDocument`, unless the reloaded background has made one itself within a second. For one created before the dev server joined (`--attach`) the browser tells the address but not the reasons, so it is made with `DOM_PARSER`, which sets no time limit on it.

### Extension pages

The popup, options, new tab, side panel, offscreen documents and every other HTML page of the build are found by reading the built HTML and following its scripts' imports, so a rebuild touches only the pages whose files changed, and never reloads the extension for them:

- A change to a page's stylesheets alone swaps them in place: the new `<link>` loads beside the old one, which is removed once it has
- Any other change reloads the page in place (`Page.reload` on its target, `location.reload()` in an iframe, `DevTools` pages, panels and sidebar panes among them) and scrolls it back to where it was once it has loaded
- A changed `devtools_page` reloads that hidden page alone: the `DevTools` window and the inspected tab stay. Its panels and sidebar panes are taken out first and created again by the new document where they were, the one on show shown again, so their `onShown`, `onHidden` and `onSearch` listeners run the new code (Chromium; a panel's own document starts over)
- `hot` (Svelte 5): a hot page's entry script is replaced with a bundle of its source compiled with `hmr: true` by the project's own `svelte/compiler`. The bundle comes from the page's own origin, so `script-src 'self'` runs it. On Chromium the browser holds the extension's own script requests (`Fetch`, one URL pattern) and answers them with the bundle, so nothing is written to the build. Firefox can't hold a request over RDP, so there the bundle is written over the built entry script in the development build output after every build (on Android, before it is copied to the device). A changed component is recompiled and evaluated into the open page, linked to the very modules it already runs, and Svelte swaps it in place: every other component and module keeps its state. A change with no HMR boundary (a `.ts` module, a component's new import or a `<script module>` export) rebuilds the bundle and reloads the page. The compiler is one `bun -e` process whose program lives in Rust. It resolves `.wxt/tsconfig.json` path aliases, `#imports` and `import.meta.env`; WXT's auto-imports (globals with no import) are not resolved. A hot page already open when the first bundles are ready, such as a start page, is reloaded onto its bundle once
- `hot` pages support Vite's `?raw` imports (`import icon from "./icon.svg?raw"`, relative or through an alias): the import is the file's text. The file is read when the page is bundled, so a change to it takes effect with the next bundle


### Downloads that outlive a reload

```toml
[resume]  # off unless urls names some
urls = ["https://*.googlevideo.com/videoplayback*"]
identity = ["itag", "lmt", "clen", "dur", "xtags"]  # query parameters naming the content; none: the whole URL does
sabr = ["https://*.googlevideo.com/videoplayback*"]  # SABR POSTs whose media segments are kept
```

The extension's own ranged `GET`s matching `urls` are held (`Fetch` on Chromium; on Firefox the parent process suspends the request and answers it with a replaced response, which needs a recent Firefox, seen working on 161, desktop and Android) and answered by the dev server, which fetches each content over its own connection, from the first byte to the last, whether or not the extension is there. A reloaded extension that asks again, even with a freshly signed URL, gets its `206` from the bytes held, and a cut or refused upstream goes on from the byte it reached with the newest URL.

The browser fetches the request itself when the server can't answer it: no single readable `Range`, an answer over 64 MiB, content over 512 MiB, a source that doesn't answer `206`, or a wait over a minute. The server makes no request with a body (`POST`) itself and adds no cookies to its requests, so `[jobs]` still holds reloads while one runs. Everything is held in memory, up to 1 GiB, until the dev server stops.

`sabr` keeps the media of `YouTube`'s `POST` streaming (SABR, `application/vnd.yt-ump`), Chromium only. The browser still makes every request it needs; the dev server reads the extension's responses on their way back and keeps each whole segment by format (`itag`, last-modified time, `xtags`). A request claiming to hold less than is kept, as a job started again after a reload does, is answered with the format's description and the segments that follow, about 8 MiB per format at a time, until the kept ones run out; the next request goes to the server, which carries on from there. Up to another 1 GiB is held; a format larger than that keeps its first segments. A response reaches the extension only once its body is complete, so name `sabr` URLs only for extensions that read whole responses (a download), not for live playback.

With a `[jobs]` hold, a download the extension started through `chrome.downloads` (not paused) counts as a running job too: its `onChanged` listeners live in the old background and cannot be restored, so the reload waits for the file. A reload forced by `max-hold-minutes` still keeps the download but loses those listeners.

A reload that happens anyway (a job outran `max-hold-minutes`, or no `[jobs]` hold) can start the job again (on Firefox the messages are recorded from each of the add-on's documents' first script on, and a background that is asleep when the reload comes has no jobs to read):

```toml
[resume]
requests = ["startDownload"]  # the `type` of each runtime message that starts a job
running = "async ({ data }) => (await chrome.storage.local.get('progress')).progress?.[data.id]?.isRunning && data.id"
progress = [{ key = "progress", field = "percent" }]  # numbers that never go backwards
```

The background records those messages. Before a reload the dev server asks `running` (a function of the message and its sender) which of them still run, answering the job's name so one asked for twice restarts once, and reads the `progress` keys of `storage.local`. The reloaded background gets the saved entries back and the latest message of each job, as if just sent; until a job passes its saved number, a lower one is written back up. The job itself starts over: only the ranged downloads above keep their bytes.

### Swapping an extension with no cleanup code

By default a new copy of a content script simply runs, and the extension retires its old copy itself (as WXT's content script context does). An extension that never cleans up after itself describes how to swap it under `[swap]`; every key is optional and the defaults are the plain swap:

```toml
[swap]
track-main-world = true      # the page's own world keeps a ledger of what each copy leaves running
order = "new-first"          # "old-first" (default): release the old copy, then run the new one
cleanup-selectors = ["[data-my-overlay]"]            # removed before the new copy runs
reload-tabs-for = ["content-scripts/main-world.js"]  # never run twice: a rebuild of it reloads the extension, then the tabs running it (Firefox: so does every reinstall)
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
- **Tabs open before the server.** There the ledger joins after the browser's own copy ran, so it knows none of that copy's nodes. A node a rebuilt copy then creates with `document.createElement` and gives an `id` takes the place of an element with the same tag and `id` beside it. Anything without an `id` can't be told from the page's own and stays until the tab reloads: name it in `cleanup-selectors`
- **Order.** `new-first` runs the new copy first and releases the old one after, so what the old copy put on the page stays until it is replaced; releasing never removes DOM nodes. A global that both copies wrap is only restored in `old-first`. An isolated world the extension started itself, before any swap, has no ledger, so its first swap is always `old-first` (found by a scan)
- **Replayed events** are fired at the new copy's own listeners only (with the event's `target` set), including listeners it adds within five seconds, so the page's own handlers never see a second event. A world without a ledger gets the event dispatched for real
- **Injected scripts** are swapped into the frames whose ledger knows a copy of them, and each time the extension injects one again after a swap the latest build runs in its place, releasing the copies already there

On Firefox the web console reaches the top frame's page world only, where the ledger, `cleanup-selectors`, `replay-events` for main-world scripts, `reload-tabs-for` and `injected-scripts` work. The content scripts' own worlds are reached in every frame, through the privileged console of each content process: each context the add-on's content scripts get keeps a ledger from before its first script, so `order`, `replay-events`, `cleanup-selectors` and `rerun-after-background-swap` work there too, and a copy whose top-level `let`, `const` or `class` an earlier one declared runs inside a function. A background change restarts the background document, where `fire-installed-event` applies too. The page world's ledger is there before the add-on's first copy runs: the open tabs get it before each install, and a hook in every content process (`Debugger` runs it past the page's CSP) installs it in each matching document as the document is created. Firefox runs the add-on's own page-world copies with no script URL (`<anonymous code>`), so they count for its one page-world file, or for all of them when it has several, and any add-on's such calls count. Each reinstall (a manifest change) releases the copies in the open tabs first and marks the tabs as handed the build, since Firefox starts every content script there itself. That would run a `reload-tabs-for` script a second time in the same document, so every reinstall then reloads each open tab running one, once. A rebuild of a `reload-tabs-for` script alone reloads its tabs without reinstalling.

### Messages and rulesets without a reload

The browser reads `_locales` and static `declarativeNetRequest` rulesets only as it loads the extension. On Chromium rebuilt messages are applied to the running one all the same; a rebuilt ruleset reloads the extension unless the project asks for it too. Firefox, desktop and Android, always takes both in natively, with no setting: its message tables are rewritten in every process (content scripts and the background are then swapped and run again, pages refreshed), and each enabled ruleset with a rebuilt file is read again. What Firefox resolved itself, `__MSG_` in the manifest and in stylesheets, keeps its text until the add-on is reinstalled.

```toml
[swap]
apply-without-reload = ["locales", "rulesets"]  # ["locales"] by default; [] reloads for both
```

- **`locales`**: `chrome.i18n.getMessage` of the background, the extension's pages and the content scripts answers from the rebuilt messages. The background and content scripts are swapped with them and every open extension page takes the change as its `[pages]` setting says (reload, `hot` in place, or closed when `keep-alive`). `__MSG_` in content and page stylesheets follows too. The toolbar button's title is set again where it still shows what the manifest gave them, and a menu created again takes its new title. Pages opened later load a `devserver-i18n.js` the server writes into the dev build and adds ahead of each page's first script, so it is off with `--extension <folder>`. Until the extension reloads, the browser's own pages keep the loaded `name`, `description` and command descriptions, which no API sets
- **`rulesets`**: the background (with the permission the extension already has) disables each changed ruleset that is enabled and adds its rules as session rules, ids from 1000000000 up. So `getEnabledRulesets` no longer lists it, the rules count against the session rule limit and obey its restrictions, and an extension that enables it again itself gets the old rules back. A ruleset that is disabled waits for a reload. Whatever reloads the extension reads the rebuilt files natively, and the stand-ins are taken out first. With `--attach`, quitting your browser while they stand in leaves the ruleset disabled until the extension is reloaded

### Keeping long-running jobs alive

An extension that runs long jobs in the background (a download, an export, a sync) tells the server how to see one running, and no save cuts it off:

```toml
[jobs]
# Evaluated in the background (or, while it sleeps, one of the extension's pages): truthy, or a
# promise of truthy, while a job runs. A function is called first
busy-when = "chrome.storage.local.get('statusProgress').then(({ statusProgress = {} }) => Object.values(statusProgress).some(entry => entry.isDownloading))"
pages = ["download-worker.html"]  # pages the jobs run in; the [pages] keep-alive pages always count
idle-check-ms = 2000              # how often a held change asks whether the jobs ended (default 2000)
max-hold-minutes = 30             # a change held this long is applied anyway, cutting the job off (default 30)
```

After each rebuild the server asks the expression once. While a job runs:

- **Held until the jobs end**: the background swap (the job's in-memory state lives in the running copy), an extension reload (a manifest change) and every reload or close of the pages the jobs run in. They are applied together, from the latest build, the moment the expression turns falsy, and the log says what waits and when it goes in
- **Applied at once**: content scripts in both worlds, stylesheets and every other extension page (the popup, options), which read the job's progress from storage as before
- Only while something is held does the server ask again, every `idle-check-ms`; with nothing held it asks nothing between saves

On Chromium, two jobs are seen without any `[jobs]` setting, and held the same way: a `chrome.identity.launchWebAuthFlow` call the background has not had its answer to, and a `chrome.tabCapture` capture that is pending or active. A flow started before the dev server joined a running background is not counted. While any job runs, open offscreen documents are held too, so what they record or play goes on.

Not covered yet: a held background is not swapped in place while the job runs (the job's module state is not handed to the new copy, since a minified build names it differently in each build), and a change that has to apply anyway (`max-hold-minutes`) cuts the job off with no replay of its requests.

### Sidecars

A program built beside the extension, such as a native messaging host, is a `[[sidecars]]` entry. It watches its own files on its own debounce, and on a change runs its command from the project root, its output prefixed with its name in the terminal and the dev log. One run at a time: edits made during a run queue exactly one more. It never waits on the extension's rebuilds, or holds them up.

```toml
[[sidecars]]
name = "companion"                         # the log prefix
watch = ["companion/src", "companion/**/*.rs"]  # paths, or globs: * within a segment, ** across, ? one character
command = ["bun", "run", "journeys"]       # run from the project root
optional = true                            # skip silently when none of the watched paths exists
after = "globalThis.reconnectCompanion?.()"  # evaluated in the extension's background once the command succeeds
debounce-ms = 800                          # the default
binaries = ["companion/target/release/companion.exe", "companion/target/release/**/companion.exe"]  # outputs a running program may be
```

**Native messaging hosts.** Windows refuses to overwrite a running program, so a build fails while the browser holds the host. Each file `binaries` names (a path, or a glob like `watch`) is renamed aside and copied back before the command runs: the running host keeps going, the build writes a free file, and the next `connectNative` starts the new one, with no reload. Name every path the build writes the program to, hard links included (Cargo links the one in `release/` to one under its intermediate folder, hence the glob). To replace the open connection too, disconnect and reconnect in `after`.

Across a swap, a content script, stylesheet or page change leaves the background's native port open. A background swap disconnects it (the host reads end of input and exits) and the new copy connects afresh, as a reload would; on Firefox a background change restarts the background document, with the same result.

`after` runs in the service worker over CDP (a sleeping worker is started for it) and in the background page through the add-on's console over RDP (a suspended event page is not reached, and the log says so). Its promise is awaited.

### Content scripts registered at runtime

Scripts the extension registers itself (`scripting.registerContentScripts`, WXT's `registration: "runtime"`) are treated like the manifest's. On Chromium the background's `register`/`update`/`unregisterContentScripts` calls report to the dev server once they settle, and `getRegisteredContentScripts()` is read beside the host access on start, after every such call and every `permissions.onAdded`/`onRemoved`, so a background swap that registers again is followed too. Each rebuild swaps them into the open frames whose entry takes them (matches, exclusions, `allFrames`, `world`, `js`, `css`), new pages get the latest build at their own moment, and a frame the extension can now reach starts them, or stops them once it can't. On Firefox they are read from the parent process on each rebuild, Manifest V2's `contentScripts.register` ones included, and swapped like the manifest's without reinstalling the add-on.

User scripts (`userScripts.register`, which needs the browser's **Allow User Scripts** switch for the extension) swap too, on Chromium (on Firefox their new files reach documents loaded from then on), when a registration names a rebuilt file: the dev server has the background register those scripts again, unchanged (`userScripts.update`), since the browser keeps the file as it first read it, and runs the new copy in every open page that ran the old one, in the same world. A user script world with no ledger has all its user scripts stopped and run again, since a scan can't tell them apart. Scripts registered as inline `code` come from the background, so they follow its swap only as far as the extension registers them again.

`devtool dev --start-url <url>` opens another page for one run (an embed test page, `about:blank`). `<BROWSER>_PATH` (e.g. `EDGE_PATH`) points at a browser installed somewhere unusual, `LANG` sets the browser's language, and each session logs to `.dev-logs/<browser>.log`. Add `user-profiles/` and `.dev-logs/` to the project's `.gitignore`.

On Windows, `devtool dev --hidden-desktop` runs the whole session on a private desktop that is never switched to: the browser is headed, yet none of its windows can show or take the foreground. For automated checks of what only a headed window does, such as a theme repaint; drive and end the browser over its debugging port. Ending the command ends everything it started.

### Packing a `.crx`

`devtool crx` packs the Chrome production build into `<name>-<version>-chrome.crx`, signed with a key it creates on the first run (keep it: it fixes the extension ID, and gitignore it). The folders are settings:

```toml
[crx]
source = "build/chrome-mv3-production"  # the production build to pack (e.g. ".output/chrome-mv3")
output-directory = "build"              # where the .crx is written
key = "keys/chrome.pem"
```

### Firefox for Android

`devtool dev --android` runs the extension in Firefox for Android on a phone or emulator. Turn on USB debugging on the device and **Settings > Remote debugging via USB** in Firefox. adb is found on `PATH`, else under `ANDROID_HOME`/`ANDROID_SDK_ROOT`, else in Android Studio's default SDK. With one device connected it is used; with several, pick one with `--android-serial <serial>` as `adb devices` lists it.

The app's own profile is used, nothing is cloned. For the session the server sets `media.volume_scale` to 0 (muted) and grants MV3 host access by default over RDP, and puts both back when it stops, a Ctrl+C while it is still starting included; a session that dies without stopping leaves the phone's Firefox muted until the next session stops, which clears the leftover value. Stopping the server leaves Firefox running, with the temporary add-on installed until Firefox restarts. The build is mirrored under `/data/local/tmp/devtool/<add-on id>/` (only changed files cross the cable) each install is a fresh copy at a new path, since Firefox keeps serving what it first read from a path, and each swap writes the new files into that copy so pages loaded later get them. Folders there that a rooted adb session (`adb root`) left behind belong to root and can't be changed; the error then names them and the commands that remove them. `[resume]` (all but `sabr`), the `[swap]` ledger and `hot` extension pages work as on desktop Firefox; the downloads the server carries are fetched by the computer, so their URLs must answer it too.

## What swaps, per browser

| Output | Chrome, Edge, Opera | Firefox, Firefox for Android |
| --- | --- | --- |
| Content scripts (main and isolated world), CSS | Swapped into every open frame, and into pages that open later | Isolated world swapped in every frame, main world and CSS in the top frame (the add-on's older stylesheet is removed, so changed and deleted rules take effect); `reload-tabs-for` scripts reload their tabs |
| Background | Swapped inside the running service worker, whatever path the manifest gives it | The background document, event page or persistent, is ended and started again; no reinstall |
| Icons | Redrawn; an icon the extension set for every tab (`action.setIcon`) is drawn again from the new files instead of the manifest's | Toolbar button, page action and sidebar icons are given new addresses and drawn again (per-tab ones set at runtime keep theirs) |
| Extension pages (popup, options, side panel...) | Stylesheets swapped in place, otherwise reloaded in place keeping the scroll position, or `hot` | Open tabs and popups: stylesheets swapped, reloaded, or `hot`; tabs a reinstall closes are opened again, and a popup it leaves open (Android) is reloaded |
| User scripts (files) | Registered again and swapped into the open pages that ran them | Documents loaded from then on run the new file; no reinstall |
| Files read on request: images, fonts, JSON, wasm and other data, `web_accessible_resources` ones included | No reload; the pages' caches are emptied, so the next request reads the new file | No reinstall; the image cache is emptied |
| `_locales` | [Applied without a reload](#messages-and-rulesets-without-a-reload) | Applied without a reinstall |
| Files the browser takes in at load (DNR rulesets and anything else the manifest names outside `web_accessible_resources`) or a script imports | Reloads the extension; rulesets can be [applied without it](#messages-and-rulesets-without-a-reload) | No reinstall: the caches are emptied, rulesets [taken in](#messages-and-rulesets-without-a-reload) |
| Manifest keys a running extension never reads (version, description, `minimum_chrome_version`, `update_url`...) | Nothing to do | Nothing to do |
| [Manifest changes the browser takes live](#manifest-changes-without-a-reload) | Applied to the running extension | Applied to the loaded add-on |
| Any other manifest change | Reloads the extension; open tabs are relinked | [Applied to the loaded add-on](#manifest-changes-without-a-reload), nearly every key |

An element already showing a changed image keeps the old one until its page asks for it again (a reload, or a new element). A script no entry, page or `injected-scripts` names still reloads the extension on Chromium; Firefox empties its script caches instead. Only a manifest change out of reach reinstalls a Firefox add-on. Sandbox pages (the manifest's `sandbox` key: Chromium, and Firefox 154 or later) take stylesheet swaps like any extension page.

### Manifest changes without a reload

Applied when no file of the build besides the ones the new manifest names takes a reload, otherwise the extension is reloaded or reinstalled as usual. While a job runs, the change is held with the rest.

**Firefox** takes every key, added, changed or removed: background (file, page, type, persistence), buttons and sidebar, `options_page`, `options_ui`, `icons`, `name`, `short_name`, `default_locale`, permissions and host permissions, content scripts, `commands`, `omnibox`, `devtools_page`, `chrome_url_overrides`, `chrome_settings_overrides`, `protocol_handlers`, `user_scripts`, `incognito`, `declarative_net_request`, `web_accessible_resources`, `content_security_policy`, even `manifest_version`. Only another `browser_specific_settings.gecko.id` (another add-on), `theme`, `theme_experiment` and `experiment_apis` reinstall.

- A button or sidebar whose title, popup, panel or icon alone changed keeps what the extension set at runtime; one changed otherwise is made anew
- The background starts again for a new `web_accessible_resources`, CSP, sandbox, background, manifest version or permissions, and for a key that comes or goes
- A content script entry with only new files also runs in the open tabs it matches; others apply to pages loaded from now on, and a removed entry's running copies stay until their page reloads

**Chrome, Edge, Opera** apply these, when every changed key is among them; `runtime.getManifest()` keeps answering the loaded manifest until the next reload:

| Key | Applied through |
| --- | --- |
| `action`, `browser_action`: title, popup, icon | `action.set*`; a value the extension set itself is kept; removing the icon reloads |
| `side_panel`: path changed, key added or removed | `sidePanel.setOptions` (a removed panel is turned off); adding it needs the `sidePanel` permission already there |
| `sidebar_action`: title and panel | Opera's `opr.sidebarAction` |
| `commands`: changed `suggested_key`s | Rebound on the extensions page, unless rebound by hand; a command added, removed or described anew reloads |
| `content_scripts`: entries added, none changed or removed | `scripting.registerContentScripts`, and started in the open tabs; needs the `scripting` permission, host access to every match, and no `include_globs`, `exclude_globs` or `match_about_blank` |
| `host_permissions`: removed, or added back after a removal | Withheld and given back on the extensions page; a host some content script still matches, and a host the extension was never loaded with, reload |

Everything else reloads, because Chromium reads a manifest once and no extension API, extensions page call or protocol method reads it again. Probed on Chrome 158, Edge 158 and Opera 141 against a manifest rewritten under the loaded extension:

| Key | What was tried | Outcome |
| --- | --- | --- |
| `name`, `default_locale` | `runtime.getManifest`, `i18n.getMessage`, `developerPrivate.getExtensionInfo` | The loaded values |
| `icons`, `options_page`, `options_ui` | Extension info, `runtime.openOptionsPage` | The loaded icon and page |
| `permissions` added or removed | `permissions.request`, `permissions.remove`; `developerPrivate` has none | "Only permissions specified in the manifest", "cannot remove required permissions" |
| `host_permissions` never loaded | `permissions.request`, `developerPrivate.addHostPermission` | Refused; the call succeeds and grants nothing |
| `optional_permissions` | `permissions.request` of a newly listed one | Refused |
| `content_scripts` removed or changed | `scripting.getRegisteredContentScripts`, `unregisterContentScripts` | Manifest entries aren't listed, and still run on new pages |
| `commands` added | `developerPrivate.updateExtensionCommand` | Ignored (a removed one could be unbound, but stays listed) |
| `background` file | `navigator.serviceWorker.register` of the new one | "The user denied permission to use Service Worker" |
| `declarative_net_request` ruleset added | `updateEnabledRulesets` | "Invalid ruleset id" |
| `web_accessible_resources`, `content_security_policy`, `externally_connectable` | A web page fetching the new resource, a `connect-src` the new CSP allows, `chrome.runtime` on a page no longer listed | All as loaded |
| `omnibox`, `devtools_page`, `chrome_url_overrides` | Extension info, a new tab | The loaded keyword, page and override |
| Any key | `Extensions.loadUnpacked` on the same folder | A full reload: extension pages close |

### What a Firefox reinstall keeps

Quitting the dev Firefox keeps the add-on's storage, and the desktop dev profile also keeps it, and the `moz-extension://` UUID, when the add-on is removed (`about:addons`). Around each reinstall:

- A host permission or content script match the manifest gained is granted before the install, since Firefox grants a manifest's origins on a first install alone. One the manifest already asked for is left as it is, revoked or not
- The add-on's menus (an event page's persisted ones, or a persistent background's) are cleared before the install, so a removed one goes and a changed one takes its new title. A build that makes none within a moment (menus made on a first install only) gets the old ones back; one that makes only some of them that way loses the rest, and one that stops making menus keeps the old ones
- `storage.session` and the alarms are there before the new build's first script; an alarm due within five seconds fires that much later, once the new background can hear it. `scripting` and `userScripts` registrations and world configurations, `declarativeNetRequest` session rules and the rulesets switched on or off at runtime are put back a second after the new background is up, where it hasn't made them itself. This wakes a sleeping event page just before the install (it then runs the files already rebuilt, or Firefox's cached ones, under the old add-on), and anything the new build removed on purpose comes back until the browser is restarted. `contentScripts.register` handles, ports, notifications and the action's badge are not carried
- The add-on's own tabs are opened again: on desktop each in its place, pinned ones pinned; on Android those the app did not keep are asked of it from the parent process, so an add-on without a background gets them back too. A sidebar that showed the add-on is shown again, whatever `open_at_install` says (a panel set at runtime goes back to the manifest's). A popup Android leaves open is reloaded onto the new build

### What a Firefox background swap keeps

Only the background document is replaced, so everything the add-on holds outside it stays: `storage.session`, alarms, script and DNR registrations, open pages, popups, the sidebar and content scripts. As on Chromium:

- Its listeners, timers, connections and in-memory state go with the old document. A page or content script holding a port to it gets `onDisconnect`, and has to connect again: name the content script in `[swap] rerun-after-background-swap` to have it run again
- Menus are removed and made anew by the new build; a build that makes none gets the old ones back (without their `onclick` functions)
- `runtime.onInstalled` ("update") is fired unless `[swap] fire-installed-event = false`; `onStartup` is not
- While a `[jobs]` job runs, the swap waits. A sleeping event page is woken first, and runs the new files once before it is started again

### What a Chromium reload keeps

Chromium drops the extension's runtime state and closes its pages as it reloads it. Around each reload (a manifest change, a stored background found stale, and one the server didn't make):

- `storage.session` and the alarms (at their next time) are there before the new background's first statement. `scripting` and `userScripts` registrations and world configurations, `declarativeNetRequest` session rules and the rulesets switched on or off at runtime are put back a second after the new background is up, where it hasn't made them itself, so anything the new build removed on purpose comes back until the browser is restarted
- The extension's own tabs (a popup page opened in one among them) are opened again in their windows and places, pinned and active as they were. A window of nothing else keeps one on the new tab page, which is navigated back
- Open side panels are opened again, a tab's own with its path, and the toolbar popup if it was open
- Relayed content scripts keep the tab id and frame id they had, so `sender.frameId` is right in subframes and `tabs.sendMessage` with a `frameId` reaches that frame. For this, just before the reload each linked content script sends the old background one message, which its own listeners don't see (an open extension page's `runtime.onMessage` does)

A frame the extension never ran in (host access granted after it loaded) is told its real tab id and frame id too: the tab by its place in the tab strip, a subframe by a browser trace of about a second, in which the page sees nothing.

A reload the server doesn't make (the extensions page's button, the extension's own `chrome.runtime.reload`, an update) can't be seen coming, so what is put back is what the extension reported as it changed and what was open about a second before. Running `[resume]` jobs restart too. Relayed content scripts then have no frame id learned beforehand. An extension with no background gets `storage.session` back in the next page of it you open, and its tabs are not reopened.

### What a Chromium background swap releases

Before the new script runs, what the old one holds is shut down, as a stopping worker's would be:

- Extension API listeners (`chrome.*`, and Opera's `opr.*`) and timers
- The worker's own listeners (`fetch`, `message`, `push`, `notificationclick` and the like, added with `addEventListener` or an `on...` property), so none runs twice
- `WebSocket`, `WebTransport`, `BroadcastChannel` and `IDBDatabase` instances: closed with their listeners removed first, so the old script neither reconnects nor blocks a database upgrade. The worker's alone; an offscreen document's connections stay
- `chrome.debugger` sessions the extension attached, so the new script can attach again
- Ports, both opened and accepted, native messaging ones included: the other end (a page, an offscreen document, another extension, a native host) gets `onDisconnect` and connects to the new copy. Offscreen documents are not reloaded. A port opened before the dev server joined a background that was already running is not known to it

On Chrome, Edge and Opera, a dev browser opened again on its profile still holds the background it stored last time. The dev server notices as that script starts and loads the extension again, once, so the latest build runs. A tab already open then gets its content scripts back in a world the dev server makes, where `chrome.runtime.connect` is missing until the tab loads again

## Themes

A theme (a manifest `theme` key and its images, no code) repaints live on every rebuild, with no restart and no tab closing. An invalid theme is reported and the browser keeps the one it shows:

| Browser | How |
| --- | --- |
| Chrome, Edge | Each build is copied into a folder of its own and loaded over the debugging pipe. The browser names an unpacked extension after its folder, so this is a different theme to it, which it switches to as a whole: every window and every open new tab page, pictures included, with no page reloading. The theme it replaces is uninstalled and its folder removed. The browser starts with every other extension off (`--disable-extensions-except`), since a theme installed in the real profile the dev profile is seeded from would otherwise be put back over the developed one |
| Firefox | Each build is copied into a folder of its own, given a new add-on id there and installed as a temporary add-on, so Firefox switches to it as a whole, pictures included (the same add-on installed again keeps drawing the pictures it already decoded). The themes it replaces are uninstalled. A build Firefox refuses leaves the current theme in place |
| Opera, Firefox for Android | Refused up front: neither can apply extension themes |

On Chrome and Edge each rebuild goes through these steps:

1. The built theme is checked: the manifest parses, colors and tints are well formed and every image is a PNG or JPEG file. An invalid theme (to this check or to the browser's own) is never a reason to relaunch
2. It is copied to `user-profiles/<browser>-themes/<time>/`, without a `key` the manifest may have (which would fix its identity), and loaded into the running browser. The build output is not touched
3. The repaint counts once the browser has written a theme pack into that folder and its colors stylesheet (`chrome://theme/colors.css`, read in a background tab that closes again) names the theme's opaque `frame`, `toolbar` and `ntp_background` colors
4. Otherwise, as a last resort, the browser the server launched is closed and launched again on the new theme, with its tabs reopened in a window that doesn't ask for the focus

## Develop it

`bun install`, then `bun run test` and `bun run lint` (the house Rust rules from lint-config).
