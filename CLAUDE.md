# What this is
A reusable Rust dev server for browser extensions (Chrome, Edge, Opera, Firefox desktop and Android). It builds an extension, sideloads it into an isolated browser and hot swaps every rebuild into it. Extensions pin a tag (`"ext-dev-server": "github:avi12/ext-dev-server#vX.Y.Z"`) and run its `devtool` binary from `node_modules`; their own Rust tooling links `crates/devtool` by path from the same copy, so the version is pinned in one place.

- `README.md`: what users configure (`devserver.toml`) and what swaps per browser
- `docs/architecture.md`: how each mechanism works and why. Read the entry for the area you change

# Layout
- Rust only, a Cargo workspace. No JavaScript or TypeScript files: JavaScript sent into a browser lives as strings in Rust. Bun only runs the toolchain
- `crates/devtool` (library + binary): `launcher/` (the `dev` command and its arguments, build, `--attach`, `--extension`, sidecars, hidden desktop), `project/` (settings), `browser/` (launch or attach per browser, adb, `theme/`), `profile/`, `snapshot.rs` (which files changed, by fingerprint), `crx.rs`
- `crates/dev-hot` (library `dev_hot`):
  - `changes/` watcher and env files, `backoff.rs` retry waits, `orchestrator/` the rebuild loop and what to apply
  - `extension/`: `refresh/` reads the built manifest, `pages/` extension pages and HMR, `content_scripts.rs`, `stage.rs` theme copies
  - `continuity/`: `jobs.rs` holds during long jobs, `resume/` downloads that outlive a reload, `swap.rs` swap settings
  - `driver/cdp/` Chromium (`access/` debug port and pipe, `bridge/` a browser the server didn't launch, `session/` per target, `supervisor/` browser-wide), `driver/rdp/` Firefox (`wire/`, `lifecycle/`, `documents/`, `browser/`, `carried/`)
- Keep directories to about 8 files and files under about 400 lines: group by concern into a subdirectory, split a file by concern
- `crates/private-desktop`: the only crate allowed `unsafe`

# Hard rules
- Never edit an extension's source, build config or built manifest, and never ask for extra permissions. Everything happens over CDP or RDP
- Hot swap rather than reload: an extension reload only for output that can't be swapped, and a page the user works on never reloads
- Project-specific behaviour is a `devserver.toml` setting (`crates/devtool/src/project.rs` owns settings and defaults), never a constant naming one extension
- Nothing polls while the loaded build is current (Firefox polls for new pages only after a swap)
- Every launched browser is muted and runs a cloned profile under the project's `user-profiles/` (Firefox for Android: the device's own profile, muted for the session)
- Only close a browser the server started, found by its profile or PID, never by program name

# Code style
House Rust rules, generated into `Cargo.toml`, `clippy.toml`, `rustfmt.toml` and `deny.toml` by `bun run lint:config`; exemptions go in `avi12-rust.local.toml` with a reason. Idiomatic Rust, early returns and `let-else`, no `unwrap`/`expect`/`panic`/indexing/`as` outside tests, `#[expect(..., reason)]` never `allow`, narrowest visibility, public items documented, named constants, files under about 400 lines. Digestible commits on `main`.

# Parallel work
Never work in a copy or sibling directory of the repository. Parallel work happens in git worktrees under `.claude/worktrees/<name>` (`git worktree add .claude/worktrees/<name> -b <branch> main`). Once its branch is merged, remove the worktree and delete the branch (`git worktree remove`, `git branch -d`).

# Checks
- `bun install`, then `bun run lint` and `bun run test` after every change
- From a shell started by another Cargo run, prefix both with `env -u CARGO_PKG_NAME`: leaked `CARGO_PKG_*` variables break them
- Fake-browser tests (`crates/dev-hot/tests/`) cover CDP and RDP, but real behaviour needs a real run:
  - `cargo build --release -p devtool`, then `target/release/devtool dev --project-root <extension> --hidden-desktop` (plus `--edge`, `--opera`, `--firefox` or `--android`)
  - Always `--hidden-desktop` on Windows, so no window takes the foreground
  - Test on an Android emulator, not a physical device, unless the owner says otherwise
  - Connect only to the debugger port your own run printed
  - Edit the extension, then check inside the browser that the new code runs: a "Hot swapped" log line alone doesn't prove it

# Release
1. Bump the version in `Cargo.toml` (workspace), `package.json` and the README's pin; update `Cargo.lock`
2. Lint and test, commit `chore(release): X.Y.Z`, tag `vX.Y.Z`
3. Push `main` and the tag, only with the owner's approval
4. Move each consuming extension's pin and commit `build: move to ext-dev-server vX.Y.Z`. No store deploys

# Known gaps
- Firefox: a required permission added live is persisted, and an Android profile still grants it in a later session whose manifest no longer asks
- Firefox: a changed gecko id, `theme`, `theme_experiment` or `experiment_apis` reinstalls, and `__MSG_` text in the manifest and stylesheets stays until one
- Chromium: many manifest keys are read only at load and reload (README table), and `runtime.getManifest()` stays old after a live apply. A removed command, a changed background `type` and an added or removed action were judged, not probed
- Chromium: until a reload, its own UI keeps the loaded `name`, `description` and command descriptions
- Chromium: a reload the server didn't make puts back the last reported state (open pages about a second old) without learned frame ids; with no background only `storage.session`
- Chromium: an offscreen document made before an attach is made again with reason `DOM_PARSER`
- Chromium: a tab open before the server keeps the nodes without an id that the browser's own MAIN-world copy inserted
- Firefox for Android: a dev server started again against the still-running app can show the earlier session's content stylesheet until that file is next saved
- Opera applies no extension themes and is refused up front
- Not tried in a real browser: `[jobs]` holds and `[resume]` job restarts across a Firefox background swap; DevTools reopening after a reload, a managed schema, default ruleset swaps and `_locales` with `--extension`; Opera for any of the above
- Intermittent, cause unknown: one Firefox attach failed to start; one Edge run left 3 frames unrelayed; on Android, one run in five did not give the restarted background an added permission's API
