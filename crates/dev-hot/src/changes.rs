//! What changed on disk.

pub mod watcher;

/// Dotenv files in WXT's development cascade; the first one naming a variable wins.
pub const ENV_FILES_MOST_SPECIFIC_FIRST: [&str; 4] = [
    ".env.development.local",
    ".env.development",
    ".env.local",
    ".env",
];
