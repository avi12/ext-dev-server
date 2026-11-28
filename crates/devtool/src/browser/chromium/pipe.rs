//! The browser's debugging pipe. Branded Chrome 137+ ignores `--load-extension` and takes an
//! unpacked extension only over this pipe, and it closes when the pipe's other end goes away.

mod developer_mode;

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::Command;

use dev_hot::driver::cdp::{ExtensionLoader, LoadRequest};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::process::Child;
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use crate::browser::startup::STARTUP_TIMEOUT;
use crate::error::{Error, Result};
use crate::launcher::log_event;

const PIPE_ARGUMENTS: [&str; 2] = [
    "--remote-debugging-pipe",
    "--enable-unsafe-extension-debugging",
];
const MESSAGE_END: u8 = 0;

/// This process's ends of the pipe.
struct Pipe {
    commands: File,
    replies: File,
}

#[derive(Serialize)]
struct Request<'a> {
    id: u64,
    #[serde(rename = "sessionId", skip_serializing_if = "Option::is_none")]
    session_id: Option<&'a str>,
    method: &'a str,
    #[serde(rename = "params")]
    parameters: Value,
}

#[derive(Deserialize)]
struct Reply {
    id: Option<u64>,
    /// Read as `Loaded` only for the load command: the other replies hold other results.
    result: Option<Value>,
    error: Option<ReplyError>,
}

/// What `Extensions.loadUnpacked` returns.
#[derive(Deserialize)]
struct Loaded {
    id: String,
}

/// The loaded extension's id, or why the browser refused it.
type LoadOutcome = std::result::Result<String, String>;

#[derive(Deserialize)]
struct ReplyError {
    message: String,
}

#[cfg(windows)]
fn spawn(mut command: Command) -> Result<(Child, Pipe)> {
    use std::os::windows::io::{AsRawHandle, OwnedHandle};

    use interprocess::unnamed_pipe::pipe;

    let (child_replies, replies) = pipe()?;
    let (commands, child_commands) = pipe()?;
    // Both ends start inheritable; a clone is not, so the browser gets its own two ends only
    let pipe = Pipe {
        commands: File::from(OwnedHandle::from(commands).try_clone()?),
        replies: File::from(OwnedHandle::from(replies).try_clone()?),
    };
    command.arg(format!(
        "--remote-debugging-io-pipes={},{}",
        child_commands.as_raw_handle().addr(),
        child_replies.as_raw_handle().addr()
    ));
    let child = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()?;
    Ok((child, pipe))
}

#[cfg(unix)]
fn spawn(mut command: Command) -> Result<(Child, Pipe)> {
    use std::os::fd::OwnedFd;

    use command_fds::{CommandFdExt, FdMapping};

    /// The descriptors Chrome reads commands from and writes replies to.
    const COMMANDS_DESCRIPTOR: i32 = 3;
    const REPLIES_DESCRIPTOR: i32 = 4;

    let (child_commands, commands) = std::io::pipe()?;
    let (replies, child_replies) = std::io::pipe()?;
    let mappings = vec![
        FdMapping {
            parent_fd: OwnedFd::from(child_commands),
            child_fd: COMMANDS_DESCRIPTOR,
        },
        FdMapping {
            parent_fd: OwnedFd::from(child_replies),
            child_fd: REPLIES_DESCRIPTOR,
        },
    ];
    command
        .fd_mappings(mappings)
        .map_err(|error| Error::Browser(error.to_string()))?;
    let child = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()?;
    let pipe = Pipe {
        commands: File::from(OwnedFd::from(commands)),
        replies: File::from(OwnedFd::from(replies)),
    };
    Ok((child, pipe))
}

fn send(commands: &mut File, request: &Request<'_>) -> Result<()> {
    let mut message = serde_json::to_vec(request)?;
    message.push(MESSAGE_END);
    commands.write_all(&message)?;
    Ok(())
}

fn reply_to(replies: &mut impl BufRead, id: u64) -> Result<Reply> {
    let mut message = Vec::new();
    loop {
        message.clear();
        let read = replies.read_until(MESSAGE_END, &mut message)?;
        let is_closed = read == 0;
        if is_closed {
            return Err(Error::Browser(
                "it exited before loading the extension".to_owned(),
            ));
        }
        message.pop_if(|byte| *byte == MESSAGE_END);
        let reply: Reply = serde_json::from_slice(&message)?;
        let is_answer = reply.id == Some(id);
        if is_answer {
            return Ok(reply);
        }
    }
}

/// The thread's side of the conversation: the pipe, and the id of the last command sent.
struct Conversation {
    commands: File,
    replies: BufReader<File>,
    last_id: u64,
}

impl Conversation {
    fn send_to(
        &mut self,
        session_id: Option<&str>,
        method: &str,
        parameters: Value,
    ) -> Result<u64> {
        self.last_id += 1;
        let request = Request {
            id: self.last_id,
            session_id,
            method,
            parameters,
        };
        send(&mut self.commands, &request)?;
        Ok(self.last_id)
    }

    /// Loads the extension, or loads it again.
    fn load(&mut self, extension_directory: &Path) -> Result<LoadOutcome> {
        let id = self.send_to(
            None,
            "Extensions.loadUnpacked",
            json!({ "path": extension_directory }),
        )?;
        let reply = reply_to(&mut self.replies, id)?;
        Ok(match (reply.result, reply.error) {
            (_, Some(error)) => Err(error.message),
            (Some(result), None) => Ok(serde_json::from_value::<Loaded>(result)?.id),
            (None, None) => Err("the browser named no extension".to_owned()),
        })
    }

    /// A command's result, once the browser answers it.
    fn call(&mut self, session_id: Option<&str>, method: &str, parameters: Value) -> Result<Value> {
        let id = self.send_to(session_id, method, parameters)?;
        let reply = reply_to(&mut self.replies, id)?;
        if let Some(error) = reply.error {
            return Err(Error::Browser(format!("{method}: {}", error.message)));
        }
        Ok(reply.result.unwrap_or_default())
    }

    /// Turns developer mode on, loads the extension, then opens `pages`, so the extension is
    /// there when they load.
    fn start(&mut self, extension_directory: &Path, pages: &[String]) -> Result<LoadOutcome> {
        let extensions_page = self.open_extensions_page()?;
        if let Err(error) = self.enable_developer_mode(&extensions_page) {
            log_event(&format!("Developer mode is as the profile has it: {error}"));
        }
        let outcome = self.load(extension_directory)?;
        for url in pages {
            self.call(None, "Target.createTarget", json!({ "url": url }))?;
        }
        // Last, so the browser is never left without a window
        let parameters = json!({ "targetId": extensions_page });
        self.call(None, "Target.closeTarget", parameters)?;
        Ok(outcome)
    }

    fn serve(&mut self, extension_directory: &Path, mut requests: mpsc::Receiver<LoadRequest>) {
        while let Some(answer) = requests.blocking_recv() {
            // A conversation that failed drops the answer, which reads as a closed pipe and
            // never as the browser refusing the extension
            if let Ok(outcome) = self.load(extension_directory) {
                answer.send(outcome.map(|_id| ())).ok();
            }
        }
    }
}

/// A browser started with its debugging pipe.
pub(super) struct Launched {
    pub(super) process: Child,
    /// The extension's id, or why the first load was refused.
    pub(super) outcome: LoadOutcome,
    pub(super) loader: ExtensionLoader,
}

/// Starts the browser and loads the extension into it. The thread holding the pipe serves every
/// later load, and lasts as long as the browser does.
pub(super) async fn launch(
    command: Command,
    extension_directory: &Path,
    pages: &[String],
) -> Result<Launched> {
    let mut command = command;
    command.args(PIPE_ARGUMENTS);
    let (child, pipe) = spawn(command)?;
    let directory = extension_directory.to_path_buf();
    let pages = pages.to_vec();
    let (loader, requests) = ExtensionLoader::channel();
    let (sender, receiver) = oneshot::channel();
    std::thread::spawn(move || {
        let mut conversation = Conversation {
            commands: pipe.commands,
            replies: BufReader::new(pipe.replies),
            last_id: 0,
        };
        sender.send(conversation.start(&directory, &pages)).ok();
        conversation.serve(&directory, requests);
        // An unread reply would fill the pipe and stall the browser
        std::io::copy(&mut conversation.replies, &mut std::io::sink()).ok();
    });
    let outcome = timeout(STARTUP_TIMEOUT, receiver)
        .await
        .map_err(|_elapsed| Error::Browser("it never answered over its pipe".to_owned()))?
        .map_err(|_closed| Error::Browser("the pipe thread stopped".to_owned()))??;
    Ok(Launched {
        process: child,
        outcome,
        loader,
    })
}

#[cfg(test)]
mod tests {
    use crate::browser::chromium::pipe::*;

    #[test]
    fn the_reply_is_picked_out_of_the_events_around_it() -> Result<()> {
        let stream = b"{\"method\":\"a\"}\0{\"id\":1,\"error\":{\"message\":\"no\"}}\0";
        let reply = reply_to(&mut BufReader::new(stream.as_slice()), 1)?;
        assert_eq!(
            reply.error.map(|error| error.message).as_deref(),
            Some("no")
        );
        Ok(())
    }
}
