//! What the dev server and its browser took once at start, which a rebuild can't apply: says so
//! when an edit changes it.

use std::path::Path;
use std::sync::Arc;

use crate::browser::firefox::gecko_id;
use crate::browser::Browser;
use crate::launcher::log_event;
use crate::profile::Environment;

/// The settings the session was started with, compared against after every build.
pub(super) struct LaunchSettings {
    environment: Arc<Environment>,
    gecko_id: Option<String>,
    /// The notices already logged for what is on disk now, so each change is told once.
    told: Vec<String>,
}

impl LaunchSettings {
    pub(super) const fn new(environment: Arc<Environment>) -> Self {
        Self {
            environment,
            gecko_id: None,
            told: Vec::new(),
        }
    }

    /// Takes the first build's output in `output` as what the browser is launched with.
    pub(super) fn launch(&mut self, browser: Browser, output: &Path) {
        self.gecko_id = built_gecko_id(browser, output);
        self.told = self.notices(
            &Environment::read(&self.environment.root, browser),
            browser,
            output,
        );
        for notice in &self.told {
            log_event(notice);
        }
    }

    /// Logs what differs from the launch since the last build, each difference once.
    pub(super) fn check(&mut self, browser: Browser, output: &Path) {
        let latest = Environment::read(&self.environment.root, browser);
        let notices = self.notices(&latest, browser, output);
        for notice in notices.iter().filter(|notice| !self.told.contains(notice)) {
            log_event(notice);
        }
        self.told = notices;
    }

    fn notices(&self, latest: &Environment, browser: Browser, output: &Path) -> Vec<String> {
        let mut notices = Vec::new();
        let stale = self.environment.changed_settings(latest);
        if !stale.is_empty() {
            notices.push(format!(
                "{} changed - the dev server and its browser keep the value they started with, restart the dev server to apply it",
                stale.join(", ")
            ));
        }
        let overridden = latest.overridden_by_process();
        if !overridden.is_empty() {
            notices.push(format!(
                "{} is set in the dev server's own environment, which wins over the .env files - unset it and restart the dev server to use the files",
                overridden.join(", ")
            ));
        }
        let id = built_gecko_id(browser, output);
        let is_renamed = id != self.gecko_id;
        if is_renamed {
            notices.push(
                "The add-on id changed - Firefox's profile was set up for the earlier one, restart the dev server to apply it"
                    .to_owned(),
            );
        }
        notices
    }
}

/// The add-on id of the build in `output`, on Firefox.
fn built_gecko_id(browser: Browser, output: &Path) -> Option<String> {
    let is_firefox = matches!(browser, Browser::Firefox | Browser::FirefoxAndroid);
    if !is_firefox {
        return None;
    }
    gecko_id(output).ok()
}
