//! `devtool dev`: set up the isolated profile, build, launch the browser with the extension and
//! rebuild on every save until the browser closes or Ctrl+C.

mod arguments;
mod attach;
pub(crate) mod build;
mod desktop;
mod log;
mod prebuilt;
mod restart_notice;
mod sidecar;
mod stop;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use dev_hot::changes::env_files;
use dev_hot::changes::watcher::{self, ChangeBatch, WatchConfig};
use dev_hot::driver::BrowserDriver;
use dev_hot::extension::refresh::PageRefresh;
use dev_hot::orchestrator::{self, Loaded};
use dev_hot::types::RelPath;
use tokio::process::Child;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub use self::arguments::DevArgs;
use self::build::ExtensionBuilder;
pub use self::log::log_event;
use self::log::{install_log_layer, open_dev_log};
use self::prebuilt::Prebuilt;
use self::restart_notice::LaunchSettings;
use crate::browser::theme::{self, ThemeLaunch};
use crate::browser::{android, chromium, firefox, Browser, Launch, ThemeSupport};
use crate::error::{Error, Result};
use crate::profile::{self, Environment};
use crate::project::{package_root, shared_workspace_paths, Project, SidecarSettings};
use crate::snapshot::Snapshot;

const WATCH_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Doubles as the write-settle window, so a build never reads a half-written source.
const REBUILD_DEBOUNCE: Duration = Duration::from_millis(800);

/// The project's sources, or the folder or zip built elsewhere.
fn watch_config(
    root: &Path,
    project: &Project,
    browser: Browser,
    workspace_paths: Vec<RelPath>,
    prebuilt: Option<&Prebuilt>,
) -> WatchConfig {
    let sources = || {
        let paths = project
            .watch
            .iter()
            .cloned()
            .chain(env_files(browser.build_target()))
            .map(RelPath::new)
            .chain(workspace_paths)
            .collect();
        (root.to_path_buf(), paths)
    };
    let built = |prebuilt: &Prebuilt| {
        let source = prebuilt.source();
        let parent = source.parent().unwrap_or(source);
        let name = source.strip_prefix(parent).unwrap_or(source);
        let paths = vec![RelPath::new(name.to_string_lossy())];
        (parent.to_path_buf(), paths)
    };
    let (root, paths) = prebuilt.map_or_else(sources, built);
    WatchConfig {
        root,
        paths,
        poll_interval: WATCH_POLL_INTERVAL,
        debounce: REBUILD_DEBOUNCE,
    }
}

/// Everything the rebuild loop runs on, whichever browser it drives.
struct Session {
    batches: mpsc::Receiver<ChangeBatch>,
    builder: ExtensionBuilder,
    /// The build the browser loads the extension from, and how its pages take a rebuild.
    loaded: Loaded,
    shutdown: CancellationToken,
    project_root: PathBuf,
    sidecars: Vec<SidecarSettings>,
}

impl Session {
    /// Rebuilds on every save until the dev browser closes or Ctrl+C.
    async fn serve(
        self,
        browser: Browser,
        closed: impl Future<Output = ()>,
        driver: impl BrowserDriver + Clone + 'static,
    ) {
        log_event(&format!(
            "{} has the extension sideloaded - watching for changes",
            browser.name()
        ));
        // A sidecar that can't watch is reported; the extension is served all the same
        let sidecars =
            sidecar::spawn_all(&self.project_root, &self.sidecars, &driver, &self.shutdown);
        if let Err(error) = sidecars {
            log_event(&format!("The sidecars are not watched: {error}"));
        }
        let releasing = driver.clone();
        let rebuilds = orchestrator::run(
            self.batches,
            self.builder,
            driver,
            self.loaded,
            self.shutdown.clone(),
        );
        let is_browser_open = tokio::select! {
            () = rebuilds => true,
            () = closed => {
                log_event("The browser closed");
                false
            }
            () = stop::stop_requested() => {
                log_event("Interrupted");
                true
            }
        };
        self.shutdown.cancel();
        // A relayed content script reaches the extension through the server alone
        if is_browser_open {
            let released = releasing.release().await;
            let is_any_released = released > 0;
            if is_any_released {
                log_event(&format!(
                    "Took the relayed content scripts out of {released} open frame(s)"
                ));
            }
        }
    }

    /// Serves Firefox for Android, then puts the device back as it was.
    async fn serve_android(self, launch: Launch<'_>, serial: Option<&str>) -> Result<()> {
        let browser = launch.browser;
        // A start changes the device, so Ctrl+C has to be caught from here on
        let interrupted = interrupt_token();
        if let Some((device, driver)) = android::launch(launch, serial, &interrupted).await? {
            Box::pin(self.serve(browser, device.wait_closed(), driver)).await;
            device.release().await;
        }
        log_event("Dev server stopped - Firefox keeps running on the device");
        Ok(())
    }

    /// Serves a Chromium theme, whose browser may be replaced while the session lasts.
    async fn serve_theme(self, launch: ThemeLaunch) -> Result<()> {
        let browser = launch.browser;
        let (driver, mut closing) = theme::launch(launch).await?;
        let closed = async move {
            closing.recv().await;
        };
        Box::pin(self.serve(browser, closed, driver)).await;
        Ok(())
    }
}

/// Resolves once the browser the server started exits; the process lives as long as the wait.
async fn exited(mut process: Child) {
    process.wait().await.ok();
}

/// A token cancelled by Ctrl+C, which no longer ends the process once this is listening.
fn interrupt_token() -> CancellationToken {
    let interrupted = CancellationToken::new();
    let token = interrupted.clone();
    tokio::spawn(async move {
        stop::stop_requested().await;
        token.cancel();
    });
    interrupted
}

/// Fails for a browser that has no way to apply an extension theme, and for one attached to: a
/// theme is taken by launching the browser for it.
fn ensure_theme_support(browser: Browser, is_attached: bool) -> Result<()> {
    if is_attached {
        return Err(Error::Browser(
            "a theme can't be developed with --attach".to_owned(),
        ));
    }
    let is_unsupported = browser.theme_support() == ThemeSupport::None;
    if is_unsupported {
        return Err(Error::Browser(format!(
            "{} can't apply extension themes",
            browser.name()
        )));
    }
    Ok(())
}

/// The first project settings found under `roots`, opening `start_url` instead when given.
fn read_project(roots: &[&Path], start_url: Option<&str>) -> Result<Project> {
    let mut project = Project::read_first(roots)?;
    if let Some(start_url) = start_url {
        start_url.clone_into(&mut project.start_url);
        project.android.start_url = Some(start_url.to_owned());
    }
    Ok(project)
}

/// Logs what the extension is loaded from.
fn announce_source(browser: Browser, prebuilt: Option<&Prebuilt>) {
    let message = prebuilt.map_or_else(
        || {
            format!(
                "Building for {} (development, inline source maps)",
                browser.name()
            )
        },
        |prebuilt| {
            format!(
                "Sideloading {} into {}",
                prebuilt.source().display(),
                browser.name()
            )
        },
    );
    log_event(&message);
}

/// Runs the dev server until the browser closes or Ctrl+C.
pub async fn run(args: DevArgs) -> Result<()> {
    if args.is_desktop_hidden {
        return desktop::run_hidden().await;
    }
    let browser = args.browser();
    let workspace_root = std::path::absolute(&args.project_root)?;
    let project_root = match &args.package {
        Some(name) => package_root(&workspace_root, name)?,
        None => workspace_root.clone(),
    };
    open_dev_log(&project_root, browser.slug())?;
    install_log_layer()?;

    let project = read_project(&[&project_root, &workspace_root], args.start_url.as_deref())?;
    let workspace_paths = if args.package.is_some() {
        shared_workspace_paths(&workspace_root, &project_root)?
    } else {
        Vec::new()
    };
    let environment = Arc::new(Environment::read(&project_root, browser));
    let profile_directory =
        profile::directory(&project_root.join(&project.profiles_directory), browser);

    let prebuilt = match &args.extension {
        Some(path) => {
            let unpacked = profile_directory.with_file_name(format!("{}-unpacked", browser.slug()));
            Some(Prebuilt::find(path, unpacked, &project_root)?)
        }
        None => None,
    };
    announce_source(browser, prebuilt.as_ref());
    // Watching starts before the build, so a save made while the browser starts is not lost
    let shutdown = CancellationToken::new();
    let watched = watch_config(
        &project_root,
        &project,
        browser,
        workspace_paths,
        prebuilt.as_ref(),
    );
    let batches = watcher::spawn(watched, shutdown.clone())?;
    let swap = match &prebuilt {
        Some(Prebuilt::Folder(_)) => prebuilt::without_writes(project.swap.settings(), browser),
        _ => project.swap.settings(),
    };
    let mut builder = ExtensionBuilder {
        project_root: project_root.clone(),
        browser,
        settings: project.build.clone(),
        output_directory: prebuilt.as_ref().map_or_else(
            || project.output_directory(&project_root, browser),
            |prebuilt| prebuilt.directory().to_path_buf(),
        ),
        prebuilt,
        swap: Arc::clone(&swap),
        built: Snapshot::default(),
        launched: LaunchSettings::new(Arc::clone(&environment)),
    };
    // The old browser only holds the profile, which the build never touches, so it stops meanwhile
    let stop_leftovers = async {
        if args.is_attached {
            return Ok(());
        }
        profile::stop_leftover_instances(&profile_directory).await
    };
    tokio::try_join!(builder.first_build(), stop_leftovers)?;
    let extension_directory = builder.output_directory.clone();
    let loaded = PageRefresh::read(&extension_directory, swap)?;
    let is_theme = loaded.is_theme;
    builder.launched.launch(browser, &extension_directory);
    if is_theme {
        ensure_theme_support(browser, args.is_attached)?;
    }

    let launch = Launch {
        browser,
        project: &project,
        profile_directory: &profile_directory,
        extension_directory: &extension_directory,
        environment: &environment,
        loaded: &loaded,
    };
    let session = Session {
        batches,
        builder,
        loaded: Loaded {
            refresh: loaded.clone(),
            pages: project.page_settings(&project_root, browser),
            jobs: project.jobs.settings(&project.pages.keep_alive),
        },
        shutdown,
        sidecars: project.sidecars.clone(),
        project_root,
    };
    Box::pin(serve_browser(&args, session, launch)).await
}

/// Launches, or attaches to, the browser the arguments name and serves it.
async fn serve_browser(args: &DevArgs, session: Session, launch: Launch<'_>) -> Result<()> {
    let Launch {
        browser,
        project,
        profile_directory,
        extension_directory,
        environment,
        loaded,
    } = launch;
    if args.is_attached {
        return Box::pin(attach::serve(session, launch)).await;
    }
    match browser {
        Browser::FirefoxAndroid => {
            return Box::pin(session.serve_android(launch, args.android_serial.as_deref())).await;
        }
        Browser::Firefox => {
            let (process, driver) = firefox::launch(launch, !args.is_marionette_disabled).await?;
            Box::pin(session.serve(browser, exited(process), driver)).await;
        }
        Browser::Chrome | Browser::Edge if loaded.is_theme => {
            let theme_launch = ThemeLaunch {
                stages: profile::theme_stages(profile_directory, browser)?,
                browser,
                loaded: loaded.clone(),
                project: project.clone(),
                environment: Arc::clone(environment),
                extension_directory: extension_directory.to_path_buf(),
                profile_directory: profile_directory.to_path_buf(),
            };
            Box::pin(session.serve_theme(theme_launch)).await?;
        }
        Browser::Chrome | Browser::Edge | Browser::Opera => {
            let started = chromium::launch(launch, None).await?;
            let closed = exited(started.process);
            Box::pin(session.serve(browser, closed, started.client)).await;
        }
    }
    profile::stop_leftover_instances(profile_directory).await?;
    log_event("Dev server stopped");
    Ok(())
}
