# What this is
A reusable Rust dev server for browser extensions. Extensions pin it in `package.json` (`"ext-dev-server": "github:avi12/ext-dev-server#vX.Y.Z"`) and run its `devtool` binary through `cargo run --manifest-path node_modules/ext-dev-server/Cargo.toml`. A project's own Rust tooling links `crates/devtool` by path from that same `node_modules` copy, so the version is pinned in one place. Every release is a tag; extensions move to a new one by bumping their pin.

# Stack
- Rust only: a Cargo workspace with `crates/dev-hot` (library `dev_hot`: watcher, rebuild loop, CDP and RDP drivers) and `crates/devtool` (library + `devtool` binary: project config, the build, profiles, the browser launch, the dev log, `crx`)
- No JavaScript or TypeScript files. JavaScript the server sends into a browser lives as strings in Rust
- Bun only for the toolchain around it (`bun run lint`, `bun run test`)

# Hard rules
- The dev server works on an extension as it is: it never edits the extension's source, its build config or the built manifest, and never asks for extra permissions. Whatever it needs it does over CDP or RDP
- It hot swaps rather than reloads: an extension reload happens only for an output that can't be swapped, and a page the user works on never reloads
- Every launched browser starts muted (`--mute-audio` on Chromium, `media.volume_scale` 0 on Firefox), on a cloned profile under the project's `user-profiles/`, never the user's real one; Firefox for Android is the exception, the device's own app and profile, muted over RDP for the session only. Only a browser the server started is ever closed, found by its profile, never by program name
- CPU and memory efficient: nothing polls while the loaded build is current; Firefox polls for new pages only after a swap, since it has no way to hold them
- Project-specific behaviour is a `devserver.toml` setting (`crates/devtool/src/project.rs`, the single source of truth for settings and their defaults), never a constant naming one extension

# Architecture
- `devtool dev` (`crates/devtool/src/launcher.rs`): reads `devserver.toml`, clones the profile, builds (`launcher/build.rs`, the project's build command with `--browser <name> --mode development` and `WXT_INLINE_SOURCEMAPS=1`), launches the browser and runs the rebuild loop until the browser closes or Ctrl+C
- Chrome, Edge and Opera get the extension over their debugging pipe (`browser/chromium/pipe.rs`, since branded Chrome ignores `--load-extension`) and serve CDP on the configured port, or the next free one; Firefox gets it as a temporary add-on over RDP
- Firefox for Android (`--android`, `browser/android.rs`, settings under `[android]`) is the same RDP target on a device: adb (`android/adb.rs`) opens the app on the start URL and forwards a free local port to `localabstract:<package>/firefox-debugger-socket`; the build is mirrored into `/data/local/tmp/devtool/<gecko id>/mirror` with only changed files pushed as one tar, the manifest last (`android/mirror.rs`, `android/tar.rs`), and each install is a copy at a new `install-<ms>` path, since Firefox caches by path. The phone's own profile is used: the mute and host-access prefs are set over RDP's preference actor and put back on stop, the session ends when the held debugger connection closes (no polling), and Firefox is left running
- After each rebuild the orchestrator (`dev-hot/src/orchestrator.rs`) compares the output's bytes and swaps what changed (`refresh.rs` reads the built manifest): content scripts in both worlds and stylesheets into every matching open frame, the background inside its running service worker (`driver/cdp/session/worker.rs`: the old copy's `chrome.*` listeners and timers are removed, the new script runs, `onInstalled` fires with `reason: "update"`), icons through `chrome.action.setIcon`. A mark on `<html>` keeps a document from being handed the same build twice
- A browser-wide CDP connection (`driver/cdp/supervisor.rs`) holds every new page, frame and background worker, pauses before each extension script and runs the latest swapped build in its place at the loaded script's own moment. It enables nothing while the loaded build is current
- Frames are matched the browser's way (`content_scripts.rs`: matches, exclusions, globs, `all_frames`, `match_about_blank`, granted host access). After a reload or a permission change, `supervisor/reconcile.rs` gives frames that lost the extension a relayed isolated world (`supervisor/relay.rs`) and stops scripts in frames that lost access. A copy the server started records its listeners, observers and timers (`session/tracking.rs`) so it can be released in one call
- Manifest keys a running extension never reads (version, description, author...) take no reload

# Code style
Follow the house Rust rules (rust-config from lint-config, generated into `Cargo.toml`, `clippy.toml`, `rustfmt.toml` and `deny.toml` by `bun run lint:config`; exemptions go in `avi12-rust.local.toml` with a reason). Early returns and `let-else`, no `unwrap`/`expect`/indexing/`as` outside unit tests, `#[expect(..., reason)]` never `allow`, narrowest visibility, every public item documented, named constants for every meaningful number and string.

# Checks
`bun run lint` and `bun run test` after every change. The fake-browser tests (`crates/dev-hot/tests/`) cover CDP and RDP without a real browser; verify real behaviour by running an extension's `bun run dev` against a local checkout.
