//! The one place programs are spawned: arguments are always an array, never a shell string, and
//! failures carry the command line and the captured stderr.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use thiserror::Error;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

/// A spawned program failed to start or exited unsuccessfully.
#[derive(Debug, Error)]
pub enum ProcessError {
    /// The program could not be started.
    #[error("could not start `{command_line}`: {source}")]
    Spawn {
        /// The program and its arguments.
        command_line: String,
        /// Why it did not start.
        #[source]
        source: std::io::Error,
    },
    /// The program ran and exited with a failure.
    #[error("`{command_line}` failed (exit code {}): {stderr}", .code.map_or_else(|| "none".to_owned(), |code| code.to_string()))]
    Failed {
        /// The program and its arguments.
        command_line: String,
        /// The exit code, absent when a signal ended it.
        code: Option<i32>,
        /// The trimmed standard error, empty when the program inherited it.
        stderr: String,
    },
}

/// A program and its arguments, ready to run.
#[derive(Debug, Clone)]
pub struct Invocation {
    program: OsString,
    args: Vec<OsString>,
    variables: Vec<(OsString, OsString)>,
    current_directory: Option<PathBuf>,
}

impl Invocation {
    /// A program with no arguments.
    pub fn new(program: impl Into<OsString>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            variables: Vec::new(),
            current_directory: None,
        }
    }

    /// Sets one more environment variable.
    #[must_use]
    pub fn env(mut self, variable: &str, value: impl AsRef<OsStr>) -> Self {
        self.variables
            .push((variable.into(), value.as_ref().to_owned()));
        self
    }

    /// Runs in `directory` instead of this process's own.
    #[must_use]
    pub fn current_directory(mut self, directory: &Path) -> Self {
        self.current_directory = Some(directory.to_path_buf());
        self
    }

    /// Appends several arguments.
    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args
            .extend(args.into_iter().map(|arg| arg.as_ref().to_owned()));
        self
    }

    fn command_line(&self) -> String {
        std::iter::once(&self.program)
            .chain(&self.args)
            .map(|part| part.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args);
        command.envs(self.variables.iter().map(|(name, value)| (name, value)));
        if let Some(directory) = &self.current_directory {
            command.current_dir(directory);
        }
        command
    }

    fn spawn_error(&self, source: std::io::Error) -> ProcessError {
        ProcessError::Spawn {
            command_line: self.command_line(),
            source,
        }
    }

    /// Runs with this process's streams; returns the exit code.
    pub async fn run_inherited(&self) -> Result<Option<i32>, ProcessError> {
        let status = self
            .command()
            .status()
            .await
            .map_err(|source| self.spawn_error(source))?;
        Ok(status.code())
    }

    /// Runs to completion, whatever the exit; returns whether it succeeded and everything it printed.
    pub async fn capture_all(&self) -> Result<(bool, String), ProcessError> {
        let output = self
            .command()
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(|source| self.spawn_error(source))?;
        let printed = [output.stdout, output.stderr].concat();
        Ok((
            output.status.success(),
            String::from_utf8_lossy(&printed).into_owned(),
        ))
    }

    /// Runs to completion, handing `on_line` every line it prints to stdout and stderr as it prints
    /// it; returns whether it succeeded. Dropping the run stops the program.
    pub async fn run_streamed(&self, mut on_line: impl FnMut(&str)) -> Result<bool, ProcessError> {
        let mut child = self
            .command()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|source| self.spawn_error(source))?;
        let mut stdout = child.stdout.take().map(|out| BufReader::new(out).lines());
        let mut stderr = child.stderr.take().map(|err| BufReader::new(err).lines());
        loop {
            let is_open = stdout.is_some() || stderr.is_some();
            if !is_open {
                break;
            }
            let line = tokio::select! {
                line = next_line(stdout.as_mut()), if stdout.is_some() => line.or_else(|| {
                    stdout = None;
                    None
                }),
                line = next_line(stderr.as_mut()), if stderr.is_some() => line.or_else(|| {
                    stderr = None;
                    None
                }),
            };
            if let Some(line) = line {
                on_line(&line);
            }
        }
        let status = child
            .wait()
            .await
            .map_err(|source| self.spawn_error(source))?;
        Ok(status.success())
    }

    /// Runs to completion capturing stdout and stderr; a non-zero exit carries the stderr.
    pub async fn capture_checked(&self) -> Result<String, ProcessError> {
        let output = self
            .command()
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(|source| self.spawn_error(source))?;
        if !output.status.success() {
            return Err(ProcessError::Failed {
                command_line: self.command_line(),
                code: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }
}

/// The next line of a stream, or `None` once it ends or fails.
async fn next_line<R: tokio::io::AsyncBufRead + Unpin>(
    lines: Option<&mut tokio::io::Lines<R>>,
) -> Option<String> {
    lines?.next_line().await.ok().flatten()
}

#[cfg(test)]
mod tests {
    use crate::process::*;

    #[test]
    fn command_line_joins_program_and_arguments() {
        let invocation = Invocation::new("git").args(["status", "-uno", "--short"]);
        assert_eq!(invocation.command_line(), "git status -uno --short");
    }

    #[tokio::test]
    async fn a_streamed_run_hands_over_every_line_and_its_outcome() -> Result<(), ProcessError> {
        let mut lines = Vec::new();
        let is_success = Invocation::new("cargo")
            .args(["--version"])
            .run_streamed(|line| lines.push(line.to_owned()))
            .await?;
        assert!(is_success);
        assert!(lines.iter().any(|line| line.starts_with("cargo ")));
        let is_failure = !Invocation::new("cargo")
            .args(["--no-such-flag"])
            .run_streamed(|_line| {})
            .await?;
        assert!(is_failure);
        Ok(())
    }

    #[tokio::test]
    async fn a_missing_program_is_a_spawn_error() {
        let outcome = Invocation::new("dev-no-such-program")
            .capture_checked()
            .await;
        assert!(matches!(outcome, Err(ProcessError::Spawn { .. })));
    }
}
