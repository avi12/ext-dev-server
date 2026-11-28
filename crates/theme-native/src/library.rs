//! The library's life: events made as it loads, a thread that waits on them off the loader lock,
//! and unloading itself when told.

use std::ffi::c_void;
use std::path::Path;

use theme_inject::names::{event_name, session_of, wide, Signal};
use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, FALSE, HANDLE, HMODULE, TRUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::LibraryLoader::{
    DisableThreadLibraryCalls, FreeLibraryAndExitThread, GetModuleFileNameW,
};
use windows_sys::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateThread, GetCurrentProcessId, WaitForMultipleObjects, INFINITE,
};

use crate::repaint::repaint_own_windows;

/// Long enough for any path Windows maps a library from.
const MODULE_PATH_CAPACITY: usize = 32_768;

/// What the waiting thread owns.
struct Library {
    module: HMODULE,
    repaint: HANDLE,
    unload: HANDLE,
}

fn own_file_name(module: HMODULE) -> Option<String> {
    let mut path = vec![0_u16; MODULE_PATH_CAPACITY];
    let capacity = u32::try_from(path.len()).ok()?;
    // SAFETY: writes at most `capacity` units into a buffer of that many
    let length = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), capacity) };
    let path = String::from_utf16_lossy(path.get(..usize::try_from(length).ok()?)?);
    Path::new(&path).file_name()?.to_str().map(str::to_owned)
}

/// A new named event; none when it already exists, which means another copy of this session's
/// library is still loaded here.
fn create_event(name: &str, is_manual_reset: bool) -> Option<HANDLE> {
    let name = wide(name);
    let manual_reset = if is_manual_reset { TRUE } else { FALSE };
    // SAFETY: default security, null-terminated name
    let event = unsafe { CreateEventW(std::ptr::null(), manual_reset, FALSE, name.as_ptr()) };
    if event.is_null() {
        return None;
    }
    // SAFETY: reads the calling thread's last error right after the create
    let is_existing = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if is_existing {
        // SAFETY: closes the handle just opened
        unsafe { CloseHandle(event) };
        return None;
    }
    Some(event)
}

fn close(library: &Library) {
    // SAFETY: both events were created by this library and are closed once
    unsafe {
        CloseHandle(library.repaint);
        CloseHandle(library.unload);
    }
}

/// Waits for the dev server's signals until told to unload, then unloads the library.
unsafe extern "system" fn serve(parameter: *mut c_void) -> u32 {
    // SAFETY: the parameter is the `Library` boxed by `start`, handed to this thread alone
    let library = unsafe { Box::from_raw(parameter.cast::<Library>()) };
    let events = [library.repaint, library.unload];
    let count = u32::try_from(events.len()).unwrap_or_default();
    loop {
        // SAFETY: waits on two events this library owns until one is set
        let woken = unsafe { WaitForMultipleObjects(count, events.as_ptr(), FALSE, INFINITE) };
        let is_repaint = woken == WAIT_OBJECT_0;
        if !is_repaint {
            break;
        }
        repaint_own_windows();
    }
    close(&library);
    let module = library.module;
    drop(library);
    // SAFETY: drops the reference `LoadLibraryW` took and ends this thread, whose code is in it
    unsafe { FreeLibraryAndExitThread(module, 0) }
}

/// Creates the events and starts the waiting thread; none when the file name names no session or
/// the session's library is already loaded here.
fn start(module: HMODULE) -> Option<()> {
    let file_name = own_file_name(module)?;
    let session = session_of(&file_name)?;
    // SAFETY: no arguments, cannot fail
    let pid = unsafe { GetCurrentProcessId() };
    let repaint = create_event(&event_name(session, pid, Signal::Repaint), false)?;
    let Some(unload) = create_event(&event_name(session, pid, Signal::Unload), true) else {
        // SAFETY: closes the event just created
        unsafe { CloseHandle(repaint) };
        return None;
    };
    let library = Box::new(Library {
        module,
        repaint,
        unload,
    });
    let parameter = Box::into_raw(library);
    // SAFETY: the thread starts only once the loader lock is released, and takes the box over
    let thread = unsafe {
        CreateThread(
            std::ptr::null(),
            0,
            Some(serve),
            parameter.cast_const().cast(),
            0,
            std::ptr::null_mut(),
        )
    };
    if thread.is_null() {
        // SAFETY: the thread never started, so the box is still this function's
        let library = unsafe { Box::from_raw(parameter) };
        close(&library);
        return None;
    }
    // SAFETY: the thread runs on without its handle
    unsafe { CloseHandle(thread) };
    Some(())
}

/// The library's entry point: refuses to load (and so leaves the browser as it was) unless its
/// file name names a dev session.
#[no_mangle]
extern "system" fn DllMain(module: HMODULE, reason: u32, _reserved: *mut c_void) -> BOOL {
    let is_attach = reason == DLL_PROCESS_ATTACH;
    if !is_attach {
        return TRUE;
    }
    // SAFETY: the module is this library's own handle
    unsafe { DisableThreadLibraryCalls(module) };
    if start(module).is_some() {
        TRUE
    } else {
        FALSE
    }
}
