//! What changed on disk.

pub mod watcher;

/// The mode of every development build, which names part of its dotenv cascade.
pub const DEVELOPMENT_MODE: &str = "development";

/// The dotenv files a development build for `browser` (as WXT names it) reads from the project
/// root, the most specific first: the first one naming a variable wins, and a non-empty variable of
/// the process environment wins over them all. This is WXT's `loadEnv`; the files Vite reads are
/// among them.
///
/// ```
/// let files = dev_hot::changes::env_files("firefox");
/// assert_eq!(files[0], ".env.development.firefox.local");
/// assert_eq!(files[7], ".env");
/// ```
pub fn env_files(browser: &str) -> [String; 8] {
    let mode = DEVELOPMENT_MODE;
    [
        format!(".env.{mode}.{browser}.local"),
        format!(".env.{mode}.{browser}"),
        format!(".env.{browser}.local"),
        format!(".env.{browser}"),
        format!(".env.{mode}.local"),
        format!(".env.{mode}"),
        ".env.local".to_owned(),
        ".env".to_owned(),
    ]
}
