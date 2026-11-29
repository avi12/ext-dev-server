//! A program run on a desktop of its own. Windows shows, activates and takes input on the input
//! desktop only, and this one is never switched to, so no window of the program, or of anything it
//! starts, can become the foreground window or cover the user's.

#![cfg(windows)]

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows_sys::Win32::Foundation::{GENERIC_ALL, TRUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::StationsAndDesktops::{CloseDesktop, CreateDesktopW, HDESK};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, ResumeThread, TerminateProcess, WaitForSingleObject,
    CREATE_SUSPENDED, INFINITE, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
};

/// `text` as a null-terminated UTF-16 string, as Windows takes it.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

const DESKTOP_PREFIX: &str = "ext-dev-server-";
const QUOTE: u16 = 0x22;
const BACKSLASH: u16 = 0x5c;
const SPACE: u16 = 0x20;
const ABANDONED_EXIT_CODE: u32 = 1;

/// The desktop, closed once nothing needs it.
struct Desktop(HDESK);

impl Drop for Desktop {
    fn drop(&mut self) {
        // SAFETY: the handle `CreateDesktopW` returned, closed once
        unsafe { CloseDesktop(self.0) };
    }
}

/// Appends `argument` quoted so the C runtime reads it back unchanged.
fn push_quoted(line: &mut Vec<u16>, argument: &OsStr) {
    line.push(QUOTE);
    let mut backslashes = 0_usize;
    for unit in argument.encode_wide() {
        let is_quote = unit == QUOTE;
        if is_quote {
            // Those before a quote are doubled, and one more escapes it
            line.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
        }
        let is_backslash = unit == BACKSLASH;
        backslashes = if is_backslash { backslashes + 1 } else { 0 };
        line.push(unit);
    }
    // Those at the end are doubled, so the closing quote stays one
    line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
    line.push(QUOTE);
}

fn command_line(arguments: &[OsString]) -> Vec<u16> {
    let mut line = Vec::new();
    for argument in arguments {
        if !line.is_empty() {
            line.push(SPACE);
        }
        push_quoted(&mut line, argument);
    }
    line.push(0);
    line
}

/// A job that ends every process in it when this one lets go of it, however this one ends: a
/// window nobody can see must not outlive its owner.
fn closing_job() -> io::Result<OwnedHandle> {
    // SAFETY: an unnamed job with default security
    let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if job.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a handle just created, owned from here on
    let job = unsafe { OwnedHandle::from_raw_handle(job) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let size = u32::try_from(size_of_val(&limits)).map_err(io::Error::other)?;
    // SAFETY: the structure the information class names, with its own size
    let is_set = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size,
        )
    };
    let is_refused = is_set == 0;
    if is_refused {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

/// Starts `arguments` on the desktop named `desktop`, suspended, with this process's standard
/// streams and console; returns the process and its main thread.
fn start_suspended(
    arguments: &[OsString],
    desktop: &mut [u16],
) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let mut line = command_line(arguments);
    let mut startup = STARTUPINFOW {
        cb: u32::try_from(size_of::<STARTUPINFOW>()).map_err(io::Error::other)?,
        lpDesktop: desktop.as_mut_ptr(),
        dwFlags: STARTF_USESTDHANDLES,
        ..Default::default()
    };
    // SAFETY: reads this process's standard handles
    unsafe {
        startup.hStdInput = GetStdHandle(STD_INPUT_HANDLE);
        startup.hStdOutput = GetStdHandle(STD_OUTPUT_HANDLE);
        startup.hStdError = GetStdHandle(STD_ERROR_HANDLE);
    }
    let mut started = PROCESS_INFORMATION::default();
    // SAFETY: the command line and desktop name are terminated, writable and outlive the call
    let is_started = unsafe {
        CreateProcessW(
            std::ptr::null(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            TRUE,
            CREATE_SUSPENDED,
            std::ptr::null(),
            std::ptr::null(),
            &raw const startup,
            &raw mut started,
        )
    };
    let is_unstarted = is_started == 0;
    if is_unstarted {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both handles come from the successful call and are owned from here on
    Ok(unsafe {
        (
            OwnedHandle::from_raw_handle(started.hProcess),
            OwnedHandle::from_raw_handle(started.hThread),
        )
    })
}

/// Runs `arguments` (the program's path first) on a new private desktop, with this process's
/// standard streams and console, and waits for it; returns its exit code.
pub fn run_on_private_desktop(arguments: &[OsString]) -> io::Result<u32> {
    let mut name = wide(&format!("{DESKTOP_PREFIX}{}", std::process::id()));
    // SAFETY: a terminated name, no device or mode, default security
    let desktop = unsafe {
        CreateDesktopW(
            name.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            GENERIC_ALL,
            std::ptr::null(),
        )
    };
    if desktop.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _desktop = Desktop(desktop);
    let job = closing_job()?;
    let (process, thread) = start_suspended(arguments, &mut name)?;
    // SAFETY: the process is still suspended, so everything it starts joins the job too
    let is_assigned =
        unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) };
    let is_unassigned = is_assigned == 0;
    if is_unassigned {
        let error = io::Error::last_os_error();
        // SAFETY: ends the process just started, which has not run yet
        unsafe { TerminateProcess(process.as_raw_handle(), ABANDONED_EXIT_CODE) };
        return Err(error);
    }
    // SAFETY: the main thread of the suspended process
    unsafe { ResumeThread(thread.as_raw_handle()) };
    // SAFETY: waits on the owned process handle
    let waited = unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) };
    let is_wait_failed = waited != WAIT_OBJECT_0;
    if is_wait_failed {
        return Err(io::Error::last_os_error());
    }
    let mut code = 0_u32;
    // SAFETY: reads the ended process's code into a local
    let is_read = unsafe { GetExitCodeProcess(process.as_raw_handle(), &raw mut code) };
    let is_unread = is_read == 0;
    if is_unread {
        return Err(io::Error::last_os_error());
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use crate::*;

    #[test]
    fn arguments_are_quoted_the_way_the_c_runtime_reads_them() {
        let arguments = [r"C:\a b\x.exe", r#"say "hi""#, r"end\"].map(OsString::from);
        let expected = r#""C:\a b\x.exe" "say \"hi\"" "end\\""#;
        assert_eq!(command_line(&arguments), wide(expected));
    }
}
