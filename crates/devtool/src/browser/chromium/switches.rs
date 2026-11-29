//! The command-line switches that depend on the browser and the project's own.

use crate::browser::Browser;

const DISABLED_FEATURES_PREFIX: &str = "--disable-features=";
const DISABLE_SYNC: &str = "--disable-sync";
/// Edge signs a new profile into the Windows account by itself.
const EDGE_IMPLICIT_SIGN_IN: &str = "msImplicitSignin";

/// The project's `extra` switches, with Edge kept signed out unless `is_edge_sign_in_allowed`.
/// Chromium reads only the last `--disable-features`, so every list is joined into one.
pub(super) fn with_defaults(
    browser: Browser,
    is_edge_sign_in_allowed: bool,
    extra: &[String],
) -> Vec<String> {
    let is_signed_out = browser == Browser::Edge && !is_edge_sign_in_allowed;
    if !is_signed_out {
        return extra.to_vec();
    }
    let mut features = vec![EDGE_IMPLICIT_SIGN_IN];
    let mut switches = vec![DISABLE_SYNC.to_owned()];
    for switch in extra {
        match switch.strip_prefix(DISABLED_FEATURES_PREFIX) {
            Some(list) => features.push(list),
            None => switches.push(switch.clone()),
        }
    }
    switches.push(format!("{DISABLED_FEATURES_PREFIX}{}", features.join(",")));
    switches
}

#[cfg(test)]
mod tests {
    use crate::browser::chromium::switches::*;

    fn extra() -> Vec<String> {
        vec![
            "--disable-features=Translate".to_owned(),
            "--lang=he".to_owned(),
        ]
    }

    #[test]
    fn edge_is_kept_signed_out_beside_the_projects_own_features() {
        assert_eq!(
            with_defaults(Browser::Edge, false, &extra()),
            [
                "--disable-sync",
                "--lang=he",
                "--disable-features=msImplicitSignin,Translate"
            ]
        );
    }

    #[test]
    fn other_browsers_and_an_allowed_sign_in_keep_the_projects_switches() {
        assert_eq!(with_defaults(Browser::Chrome, false, &extra()), extra());
        assert_eq!(with_defaults(Browser::Edge, true, &extra()), extra());
    }
}
