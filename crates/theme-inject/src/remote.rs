//! Win32 calls into the browser process the dev server launched: load the library there the way
//! Windows loads any library (a remote thread running `LoadLibraryW`), signal its events, and watch
//! it unload.

use std::ffi::c_void;
use std::path::Path;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, MODULEENTRY32W, TH32CS_SNAPMODULE,
    TH32CS_SNAPMODULE32,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};
use windows_sys::Win32::System::Threading::{
    CreateRemoteThread, GetExitCodeThread, OpenEventW, OpenProcess, SetEvent, WaitForSingleObject,
    EVENT_MODIFY_STATE, LPTHREAD_START_ROUTINE, PROCESS_CREATE_THREAD, PROCESS_QUERY_INFORMATION,
    PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE, SYNCHRONIZATION_SYNCHRONIZE,
};

use crate::names::{event_name, wide, Signal};

const KERNEL32: &str = "kernel32.dll";
const LOAD_LIBRARY: &[u8] = b"LoadLibraryW\0";
/// How long the browser's loader may take to map the library and run its entry point.
const LOAD_TIMEOUT: Duration = Duration::from_secs(10);
const UNLOAD_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Why the library could not be loaded.
#[derive(Debug)]
pub enum InjectError {
    /// A Win32 call failed, with the error it left.
    Win32 {
        /// The call.
        call: &'static str,
        /// `GetLastError` after it.
        error: std::io::Error,
    },
    /// The browser's loader did not finish in time.
    TimedOut,
    /// The library refused to load (its entry point found no session in its file name).
    Refused,
}

impl std::fmt::Display for InjectError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Win32 { call, error } => write!(formatter, "{call} failed: {error}"),
            Self::TimedOut => formatter.write_str("the browser did not load the library in time"),
            Self::Refused => formatter.write_str("the library refused to load"),
        }
    }
}

impl std::error::Error for InjectError {}

fn last_error(call: &'static str) -> InjectError {
    InjectError::Win32 {
        call,
        error: std::io::Error::last_os_error(),
    }
}

/// A handle closed when dropped.
struct Owned(HANDLE);

impl Owned {
    fn new(handle: HANDLE, call: &'static str) -> Result<Self, InjectError> {
        let is_invalid = handle.is_null() || handle == INVALID_HANDLE_VALUE;
        if is_invalid {
            return Err(last_error(call));
        }
        Ok(Self(handle))
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle came from a successful Win32 open or create and is closed once
        unsafe { CloseHandle(self.0) };
    }
}

/// Memory reserved in another process, released when dropped.
struct RemoteBuffer<'process> {
    process: &'process Owned,
    address: *mut c_void,
}

impl Drop for RemoteBuffer<'_> {
    fn drop(&mut self) {
        // SAFETY: `address` was reserved in this process by `VirtualAllocEx` and is released once
        unsafe { VirtualFreeEx(self.process.0, self.address, 0, MEM_RELEASE) };
    }
}

fn load_library_routine() -> Result<LPTHREAD_START_ROUTINE, InjectError> {
    let kernel32 = wide(KERNEL32);
    // SAFETY: a null-terminated module name; kernel32 is mapped in every process
    let module = unsafe { GetModuleHandleW(kernel32.as_ptr()) };
    if module.is_null() {
        return Err(last_error("GetModuleHandleW"));
    }
    // SAFETY: a null-terminated export name of a module that stays mapped
    let Some(routine) = (unsafe { GetProcAddress(module, LOAD_LIBRARY.as_ptr()) }) else {
        return Err(last_error("GetProcAddress"));
    };
    // SAFETY: LoadLibraryW takes one pointer and returns a pointer-sized value, which is the shape
    // of a thread start routine; kernel32 is mapped at the same address in every process of a boot
    Ok(Some(unsafe {
        std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            unsafe extern "system" fn(*mut c_void) -> u32,
        >(routine)
    }))
}

/// Writes `library`'s path into the process and has its loader load it.
fn load_remote(process: &Owned, library: &[u16]) -> Result<(), InjectError> {
    let size = size_of_val(library);
    // SAFETY: reserves fresh memory in a process opened with PROCESS_VM_OPERATION
    let address = unsafe {
        VirtualAllocEx(
            process.0,
            std::ptr::null(),
            size,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        )
    };
    if address.is_null() {
        return Err(last_error("VirtualAllocEx"));
    }
    let buffer = RemoteBuffer { process, address };
    // SAFETY: copies `size` bytes from a live slice into the `size` bytes just reserved
    let is_written = unsafe {
        WriteProcessMemory(
            process.0,
            buffer.address,
            library.as_ptr().cast(),
            size,
            std::ptr::null_mut(),
        )
    };
    let is_refused = is_written == 0;
    if is_refused {
        return Err(last_error("WriteProcessMemory"));
    }
    let routine = load_library_routine()?;
    // SAFETY: the routine is LoadLibraryW and its one argument the path written above, which
    // outlives the thread because the buffer is released only after the thread is waited on
    let thread = unsafe {
        CreateRemoteThread(
            process.0,
            std::ptr::null(),
            0,
            routine,
            buffer.address,
            0,
            std::ptr::null_mut(),
        )
    };
    let thread = Owned::new(thread, "CreateRemoteThread")?;
    let timeout = u32::try_from(LOAD_TIMEOUT.as_millis()).unwrap_or(u32::MAX);
    // SAFETY: waits on a thread handle owned above
    let is_finished = unsafe { WaitForSingleObject(thread.0, timeout) } == WAIT_OBJECT_0;
    if !is_finished {
        // The thread may still read the path, so its memory is left to the process
        std::mem::forget(buffer);
        return Err(InjectError::TimedOut);
    }
    let mut module = 0_u32;
    // SAFETY: reads the exit code of a finished thread into a local
    let is_exit_code_unread = unsafe { GetExitCodeThread(thread.0, &raw mut module) } == 0;
    if is_exit_code_unread {
        return Err(last_error("GetExitCodeThread"));
    }
    // LoadLibraryW's result, truncated to 32 bits: zero only when it failed
    let is_load_failed = module == 0;
    if is_load_failed {
        return Err(InjectError::Refused);
    }
    Ok(())
}

/// Loads `library` into process `pid`, which must be the browser the caller launched.
pub fn inject(pid: u32, library: &Path) -> Result<(), InjectError> {
    let access = PROCESS_CREATE_THREAD
        | PROCESS_QUERY_INFORMATION
        | PROCESS_VM_OPERATION
        | PROCESS_VM_WRITE
        | PROCESS_VM_READ;
    // SAFETY: opens a process by id with the rights the load needs
    let process = Owned::new(unsafe { OpenProcess(access, 0, pid) }, "OpenProcess")?;
    let path = wide(&library.to_string_lossy());
    load_remote(&process, &path)
}

/// Sets `signal`'s event of the library of `session` in process `pid`; false when that library
/// isn't loaded there.
pub fn signal(session: &str, pid: u32, signal: Signal) -> bool {
    let name = wide(&event_name(session, pid, signal));
    // SAFETY: opens a named event, null-terminated name
    let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
    let Ok(event) = Owned::new(event, "OpenEventW") else {
        return false;
    };
    // SAFETY: sets an event opened with EVENT_MODIFY_STATE
    unsafe { SetEvent(event.0) != 0 }
}

/// Waits up to `timeout` for the library of `session` in process `pid` to close its events, which
/// it does as it unloads; tells whether it did.
pub fn wait_until_unloaded(session: &str, pid: u32, timeout: Duration) -> bool {
    let name = wide(&event_name(session, pid, Signal::Unload));
    let deadline = Instant::now() + timeout;
    loop {
        // SAFETY: opens a named event, null-terminated name
        let event = unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr()) };
        if Owned::new(event, "OpenEventW").is_err() {
            return true;
        }
        let is_out_of_time = Instant::now() >= deadline;
        if is_out_of_time {
            return false;
        }
        std::thread::sleep(UNLOAD_POLL_INTERVAL);
    }
}

fn module_name(entry: &MODULEENTRY32W) -> String {
    let length = entry
        .szModule
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(entry.szModule.len());
    String::from_utf16_lossy(entry.szModule.get(..length).unwrap_or_default())
}

/// Whether process `pid` has a module whose file name is `file_name` mapped.
pub fn is_module_loaded(pid: u32, file_name: &str) -> bool {
    // SAFETY: snapshots the modules of one process
    let snapshot =
        unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) };
    let Ok(snapshot) = Owned::new(snapshot, "CreateToolhelp32Snapshot") else {
        return false;
    };
    // SAFETY: a plain-data struct, zero is a valid value of every field
    let mut entry: MODULEENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = u32::try_from(size_of::<MODULEENTRY32W>()).unwrap_or(u32::MAX);
    // SAFETY: walks the snapshot with an entry whose size field is set
    let mut has_entry = unsafe { Module32FirstW(snapshot.0, &raw mut entry) } != 0;
    while has_entry {
        if module_name(&entry).eq_ignore_ascii_case(file_name) {
            return true;
        }
        // SAFETY: as above
        has_entry = unsafe { Module32NextW(snapshot.0, &raw mut entry) } != 0;
    }
    false
}
