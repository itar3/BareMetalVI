//! Overrides of shared Windows APIs whose console meaning differs.
//!
//! Only the differences live here; everything else passes through to the
//! host (see `HostPolicy`).
#![allow(non_snake_case)]
// Title code calls these through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{CStr, c_void};

use crate::{HleModule, HostPolicy, hle_export, registry, runtime};

/// `GetModuleHandleW(NULL)` must return the title's image, not our exe;
/// title images and our console modules are found by name.
pub extern "system" fn GetModuleHandleW(name: *const u16) -> *mut c_void {
    if name.is_null() {
        return runtime::main_image().unwrap_or(0) as *mut c_void;
    }
    find_module(&wide(name), false).unwrap_or_else(|| host::get_module_handle_w(name))
}

/// See [`GetModuleHandleW`].
pub extern "system" fn GetModuleHandleA(name: *const u8) -> *mut c_void {
    if name.is_null() {
        return runtime::main_image().unwrap_or(0) as *mut c_void;
    }
    find_module(&narrow(name), false).unwrap_or_else(|| host::get_module_handle_a(name))
}

/// A NUL-terminated string from the title.
fn narrow(text: *const u8) -> String {
    // SAFETY: the title passes a NUL-terminated string.
    unsafe { CStr::from_ptr(text.cast()) }
        .to_string_lossy()
        .into_owned()
}

/// See [`narrow`].
fn wide(text: *const u16) -> String {
    // SAFETY: the title passes a NUL-terminated string.
    unsafe {
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
    }
}

/// A title image's path is its original file, not our cache copy;
/// `NULL` means the title's exe.
pub extern "system" fn GetModuleFileNameW(module: *mut c_void, out: *mut u16, size: u32) -> u32 {
    let Some(path) = title_path(module) else {
        return host::get_module_file_name_w(module, out, size);
    };
    let wide: Vec<u16> = path.encode_utf16().collect();
    copy_truncated(&wide, title_buffer(out, size))
}

/// See [`GetModuleFileNameW`].
pub extern "system" fn GetModuleFileNameA(module: *mut c_void, out: *mut u8, size: u32) -> u32 {
    let Some(path) = title_path(module) else {
        return host::get_module_file_name_a(module, out, size);
    };
    copy_truncated(path.as_bytes(), title_buffer(out, size))
}

/// The title's buffer of `size` elements; none for a null pointer (a slice
/// may not start at null, even an empty one, so `(NULL, 0)` would be
/// undefined behaviour).
fn title_buffer<'a, T>(out: *mut T, size: u32) -> &'a mut [T] {
    if out.is_null() {
        return &mut [];
    }
    // SAFETY: the title passes a buffer of `size` elements.
    unsafe { std::slice::from_raw_parts_mut(out, size as usize) }
}

fn title_path(module: *mut c_void) -> Option<String> {
    let base = if module.is_null() {
        runtime::main_image()?
    } else {
        module as usize
    };
    let path = runtime::image_path(base)?;
    Some(host::format_title_path(&path))
}

/// `GetModuleFileName`'s contract: copy with a NUL; if it does not fit,
/// truncate to the buffer, report `ERROR_INSUFFICIENT_BUFFER` and return
/// the buffer size. A name that fits clears the last error, as the host
/// does: titles tell a truncated name from a whole one by it.
fn copy_truncated<T: Copy + Default>(text: &[T], out: &mut [T]) -> u32 {
    let Some(room) = out.len().checked_sub(1) else {
        host::set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    };
    let n = text.len().min(room);
    out[..n].copy_from_slice(&text[..n]);
    out[n] = T::default();
    if n < text.len() {
        host::set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return out.len() as u32;
    }
    host::set_last_error(ERROR_SUCCESS);
    n as u32
}

const ERROR_SUCCESS: u32 = 0;

const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

/// Console-only DLLs we implement load as a pseudo handle (titles load
/// `xgameruntime.dll` this way), the title's DLLs as the images we map
/// (on first use if nothing imports them); anything else loads on the host.
pub extern "system" fn LoadLibraryExA(
    name: *const u8,
    file: *mut c_void,
    flags: u32,
) -> *mut c_void {
    if !name.is_null()
        && let Some(handle) = find_module(&narrow(name), runs_code(flags))
    {
        return handle;
    }
    host::load_library_ex_a(name, file, flags)
}

/// See [`LoadLibraryExA`].
pub extern "system" fn LoadLibraryExW(
    name: *const u16,
    file: *mut c_void,
    flags: u32,
) -> *mut c_void {
    if !name.is_null()
        && let Some(handle) = find_module(&wide(name), runs_code(flags))
    {
        return handle;
    }
    host::load_library_ex_w(name, file, flags)
}

/// False for loads as data or resources (`DONT_RESOLVE_DLL_REFERENCES`,
/// `LOAD_LIBRARY_AS_DATAFILE(_EXCLUSIVE)`, `AS_IMAGE_RESOURCE`): those run
/// no code, so a title DLL we have not mapped can go to the host.
fn runs_code(flags: u32) -> bool {
    flags & (0x1 | 0x2 | 0x20 | 0x40) == 0
}

pub extern "system" fn LoadLibraryA(name: *const u8) -> *mut c_void {
    LoadLibraryExA(name, std::ptr::null_mut(), 0)
}

pub extern "system" fn LoadLibraryW(name: *const u16) -> *mut c_void {
    LoadLibraryExW(name, std::ptr::null_mut(), 0)
}

/// Looks up our implementations behind a pseudo handle; real modules go to
/// the host.
pub extern "system" fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void {
    if name.is_null() {
        host::set_last_error(ERROR_PROC_NOT_FOUND);
        return std::ptr::null_mut();
    }
    // `NULL` is the process's exe, which for the title is its own image.
    let module = if module.is_null() {
        runtime::main_image().unwrap_or(0) as *mut c_void
    } else {
        module
    };
    let Some(m) = registry().iter().find(|m| handle(m) == module) else {
        return host_override(module, name).unwrap_or_else(|| host::get_proc_address(module, name));
    };
    // Values below 0x10000 are ordinals (stored as `"#<n>"`, e.g. `gameinput.dll` `#1`).
    let lookup = if (name as usize) < 0x1_0000 {
        std::borrow::Cow::Owned(format!("#{}", name as usize))
    } else {
        // SAFETY: not an ordinal, so the title passes a NUL-terminated name.
        unsafe { CStr::from_ptr(name.cast()) }.to_string_lossy()
    };
    match m.exports.iter().find(|e| e.name == lookup) {
        #[allow(clippy::unnecessary_cast)] // `usize` here, a pointer elsewhere
        Some(e) => title_callable(e.address as usize),
        None => {
            tracing::warn!(module = m.name, name = %lookup, "GetProcAddress: not implemented");
            host::set_last_error(ERROR_PROC_NOT_FOUND);
            std::ptr::null_mut()
        }
    }
}

/// Natively our functions run with the host's GS, so title code calls them
/// through a bridge stub; elsewhere the address itself.
fn title_callable(address: usize) -> *mut c_void {
    #[cfg(target_os = "macos")]
    let address = crate::host_posix::fake_dll::bridged(address).unwrap_or(0);
    address as *mut c_void
}

/// What a host module's `name` (or ordinal) is bound to at import binding
/// when we override it: a title that looks a function up by name must not
/// get past our overrides (the network guard, path rewriting).
fn host_override(module: *mut c_void, name: *const u8) -> Option<*mut c_void> {
    // Host modules are fake handles without a file on the native host.
    if !cfg!(windows) || module.is_null() || runtime::image_path(module as usize).is_some() {
        return None;
    }
    let symbol = if (name as usize) < 0x1_0000 {
        format!("#{}", name as usize)
    } else {
        narrow(name)
    };
    let mut path = [0u16; 260];
    let len = host::get_module_file_name_w(module, path.as_mut_ptr(), path.len() as u32) as usize;
    let path = String::from_utf16_lossy(&path[..len.min(path.len())]);
    let file = path.rsplit('\\').next()?;
    crate::registry::lookup(file, &symbol).map(|address| address as *mut c_void)
}

/// Our pseudo modules and the title's images stay loaded: `LoadLibrary`
/// took no reference on them, so the host's count must not drop.
pub extern "system" fn FreeLibrary(module: *mut c_void) -> i32 {
    if registry().iter().any(|m| handle(m) == module)
        || runtime::image_path(module as usize).is_some()
    {
        return 1;
    }
    host::free_library(module)
}

/// Title images hear of thread starts and ends from us, not from the
/// Windows loader (`baremetal_loader::disable_thread_calls`).
pub extern "system" fn DisableThreadLibraryCalls(module: *mut c_void) -> i32 {
    host::disable_thread_library_calls(module)
}

/// Title debug output goes to our log (no debugger needs to be attached).
pub extern "system" fn OutputDebugStringA(text: *const u8) {
    if !text.is_null() {
        let text = narrow(text);
        host::note_title_output(text.trim());
        tracing::info!(target: "title", "{}", text.trim_end());
    }
}

/// See [`OutputDebugStringA`].
pub extern "system" fn OutputDebugStringW(text: *const u16) {
    if !text.is_null() {
        let text = wide(text);
        host::note_title_output(text.trim());
        tracing::info!(target: "title", "{}", text.trim_end());
    }
}

/// The CRT's `exit`, through which the title's entry point returns: logs
/// the code and the caller, then exits on the host.
pub extern "C" fn exit(code: i32) -> ! {
    tracing::warn!(code, from = %host::callers(), "title exits");
    host::exit(code)
}

/// The CRT's `abort` (also reached from `terminate`): logged like [`exit`].
pub extern "C" fn abort() -> ! {
    tracing::error!(from = %host::callers(), "title aborts");
    host::abort()
}

/// The CRT's `terminate` and the STL's invalid-argument exit: logged, then
/// the host's `abort`.
pub extern "C" fn terminate() -> ! {
    tracing::error!(from = %host::callers(), "title calls terminate");
    host::abort()
}

/// See [`terminate`].
pub extern "C" fn _invalid_parameter_noinfo_noreturn() -> ! {
    tracing::error!(from = %host::callers(), "title passed an invalid parameter");
    host::abort()
}

/// The title's unhandled-exception filter. Ours stands in front of it and
/// reports the crash first; the title still gets its own back.
static TITLE_FILTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub extern "system" fn SetUnhandledExceptionFilter(filter: usize) -> usize {
    host::set_unhandled_exception_filter(report_unhandled);
    TITLE_FILTER.swap(filter, std::sync::atomic::Ordering::AcqRel)
}

extern "system" fn report_unhandled(info: *const c_void) -> i32 {
    host::report_unhandled(info);
    match TITLE_FILTER.load(std::sync::atomic::Ordering::Acquire) {
        0 => 0, // EXCEPTION_CONTINUE_SEARCH
        filter => {
            // SAFETY: the title registered this filter.
            unsafe { crate::title::call(filter, &[info as u64]) as u32 as i32 }
        }
    }
}

/// See [`exit`]; only the current process is logged.
pub extern "system" fn TerminateProcess(process: *mut c_void, code: u32) -> i32 {
    if process as isize == -1 {
        tracing::warn!(code, from = %host::callers(), "title terminates the process");
    }
    host::terminate_process(process, code)
}

/// The pseudo handle of one of our modules: its address, never a real image.
fn handle(m: &HleModule) -> *mut c_void {
    m as *const HleModule as *mut c_void
}

/// The title's images and our console modules by name; `None` leaves the
/// name to the host, which only DLLs `HostPolicy` passes through get (as at
/// import binding); others fail. With `load`, a title DLL not mapped yet is
/// mapped now.
fn find_module(path: &str, load: bool) -> Option<*mut c_void> {
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    // As the Windows loader does, a name without extension means a DLL.
    let file = if file.contains('.') {
        file.to_owned()
    } else {
        format!("{file}.dll")
    };
    // Loads go through the title DLL loader first: it waits for a DLL that
    // another thread is still initialising, as the Windows loader lock does.
    if load {
        match runtime::load_title_dll(&file) {
            Ok(Some(base)) => return Some(base as *mut c_void),
            Ok(None) => {}
            // Not the host: it would load the unpatched DLL from the title's folder.
            Err(error) => {
                tracing::error!(dll = file, %error, "mapping a title DLL failed");
                host::set_last_error(ERROR_MOD_NOT_FOUND);
                return Some(std::ptr::null_mut());
            }
        }
    }
    if let Some(base) = runtime::image_named(&file) {
        return Some(base as *mut c_void);
    }
    // DLLs the host has too are real host modules, whatever `--strict` says.
    let host_dll = HostPolicy::default().allows(&file);
    if !host_dll && let Some(m) = registry().iter().find(|m| m.serves(&file)) {
        if load {
            tracing::info!(dll = file, "loaded as a pseudo module");
        }
        return Some(handle(m));
    }
    if host_dll {
        return None;
    }
    // Any other host DLL (wininet, urlmon, ...) is beyond what we guard, and
    // the console does not have it.
    refuse(&file);
    host::set_last_error(ERROR_MOD_NOT_FOUND);
    Some(std::ptr::null_mut())
}

/// Logs a DLL name the title is refused, once.
fn refuse(file: &str) {
    static REFUSED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let file = file.to_ascii_lowercase();
    let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
    if refused.contains(&file) {
        return;
    }
    refused.push(file.clone());
    drop(refused);
    tracing::warn!(dll = file, from = %host::callers(), "a host DLL outside the host policy: refused");
}

const ERROR_MOD_NOT_FOUND: u32 = 126;
const ERROR_PROC_NOT_FOUND: u32 = 127;

/// Suspends only the title's own threads. Under Wine on Rosetta, a thread
/// of ours suspended while Wine held its virtual memory lock left the lock
/// held for good, and every thread that allocated or faulted waited on it
/// (#50: a shader pipeline worker suspended inside a server call made from
/// `NtQueryVolumeInformationFile`). Threads that start outside the title's
/// images (baremetal's, Wine's, D3DMetal's) are reported as suspended
/// without being stopped; the title cannot tell, as it never made them.
pub extern "system" fn SuspendThread(thread: *mut c_void) -> u32 {
    host::suspend_thread(thread)
}

pub(crate) fn module() -> HleModule {
    #[allow(unused_mut)]
    let mut module = HleModule {
        name: "kernel",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-libraryloader-*",
            "api-ms-win-core-processthreads-*",
            "api-ms-win-core-debug-*",
            "api-ms-win-core-errorhandling-*",
            "api-ms-win-crt-runtime-*",
        ],
        exports: vec![
            hle_export!(GetModuleHandleW),
            hle_export!(GetModuleHandleA),
            hle_export!(GetModuleFileNameW),
            hle_export!(GetModuleFileNameA),
            hle_export!(LoadLibraryExA),
            hle_export!(LoadLibraryExW),
            hle_export!(LoadLibraryA),
            hle_export!(LoadLibraryW),
            hle_export!(GetProcAddress),
            hle_export!(FreeLibrary),
            hle_export!(DisableThreadLibraryCalls),
            hle_export!(OutputDebugStringA),
            hle_export!(OutputDebugStringW),
            hle_export!(exit),
            hle_export!(abort),
            hle_export!(terminate),
            hle_export!(_invalid_parameter_noinfo_noreturn),
            hle_export!(TerminateProcess),
        ],
    };
    // On macOS the host's own versions (`host_posix`) are the real ones: the
    // exception dispatcher and Mach thread control live there.
    #[cfg(windows)]
    module.exports.extend([
        hle_export!(SetUnhandledExceptionFilter),
        hle_export!(SuspendThread),
    ]);
    module
}

/// The return addresses above the caller, as `module+rva`, for logs.
#[cfg(feature = "diagnostics")]
pub(crate) fn callers() -> String {
    host::callers()
}

#[cfg(windows)]
mod host {
    use std::ffi::c_void;

    use windows_sys::Win32::Foundation::{FreeLibrary, SetLastError};
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    use windows_sys::Win32::System::LibraryLoader::{
        DisableThreadLibraryCalls, GetModuleFileNameA, GetModuleFileNameW, GetModuleHandleA,
        GetModuleHandleW, GetProcAddress, LoadLibraryExA, LoadLibraryExW,
    };
    use windows_sys::Win32::System::Threading::TerminateProcess;

    use crate::modules::files::host;

    unsafe extern "C" {
        #[link_name = "exit"]
        fn crt_exit(code: i32) -> !;
        #[link_name = "abort"]
        fn crt_abort() -> !;
    }

    // SAFETY (every function): forwarding the title's own arguments to the
    // host API of the same name.

    pub(super) fn get_module_handle_w(name: *const u16) -> *mut c_void {
        // SAFETY: see above.
        unsafe { GetModuleHandleW(name) }
    }

    pub(super) fn get_module_handle_a(name: *const u8) -> *mut c_void {
        // SAFETY: see above.
        unsafe { GetModuleHandleA(name) }
    }

    pub(super) fn get_module_file_name_w(module: *mut c_void, out: *mut u16, size: u32) -> u32 {
        // SAFETY: see above.
        unsafe { GetModuleFileNameW(module, out, size) }
    }

    pub(super) fn get_module_file_name_a(module: *mut c_void, out: *mut u8, size: u32) -> u32 {
        // SAFETY: see above.
        unsafe { GetModuleFileNameA(module, out, size) }
    }

    pub(super) fn format_title_path(path: &std::path::Path) -> String {
        path.to_string_lossy().into_owned()
    }

    pub(super) fn set_last_error(code: u32) {
        // SAFETY: see above.
        unsafe { SetLastError(code) }
    }

    pub(super) fn load_library_ex_a(name: *const u8, file: *mut c_void, flags: u32) -> *mut c_void {
        // SAFETY: see above.
        unsafe { LoadLibraryExA(name, file, flags) }
    }

    pub(super) fn load_library_ex_w(
        name: *const u16,
        file: *mut c_void,
        flags: u32,
    ) -> *mut c_void {
        // SAFETY: see above.
        unsafe { LoadLibraryExW(name, file, flags) }
    }

    pub(super) fn get_proc_address(module: *mut c_void, name: *const u8) -> *mut c_void {
        // SAFETY: see above.
        unsafe { GetProcAddress(module, name) }.map_or(std::ptr::null_mut(), |f| f as *mut c_void)
    }

    pub(super) fn free_library(module: *mut c_void) -> i32 {
        // SAFETY: see above.
        unsafe { FreeLibrary(module) }
    }

    pub(super) fn disable_thread_library_calls(module: *mut c_void) -> i32 {
        match baremetal_loader::disable_thread_calls(module as usize) {
            Some(done) => i32::from(done),
            // SAFETY: see above.
            None => unsafe { DisableThreadLibraryCalls(module) },
        }
    }

    pub(super) fn exit(code: i32) -> ! {
        // SAFETY: see above.
        unsafe { crt_exit(code) }
    }

    pub(super) fn abort() -> ! {
        // SAFETY: see above.
        unsafe { crt_abort() }
    }

    pub(super) fn terminate_process(process: *mut c_void, code: u32) -> i32 {
        // SAFETY: see above.
        unsafe { TerminateProcess(process, code) }
    }

    pub(super) fn set_unhandled_exception_filter(filter: extern "system" fn(*const c_void) -> i32) {
        // SAFETY: our filter takes the exception pointers as an opaque pointer.
        unsafe {
            windows_sys::Win32::System::Diagnostics::Debug::SetUnhandledExceptionFilter(
                std::mem::transmute::<
                    extern "system" fn(*const c_void) -> i32,
                    windows_sys::Win32::System::Diagnostics::Debug::LPTOP_LEVEL_EXCEPTION_FILTER,
                >(filter),
            )
        };
    }

    pub(super) fn report_unhandled(info: *const c_void) {
        // SAFETY: the system's exception pointers, passed to the filter.
        unsafe { baremetal_loader::report_unhandled(info.cast()) };
    }

    pub(super) fn note_title_output(line: &str) {
        baremetal_loader::note_title_output(line);
    }

    /// Our caller's callers, as `module+rva`.
    pub(super) fn callers() -> String {
        let mut frames = [std::ptr::null_mut(); 12];
        // SAFETY: fills at most `frames.len()` return addresses.
        let n = unsafe {
            RtlCaptureStackBackTrace(
                2,
                frames.len() as u32,
                frames.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        };
        let names: Vec<_> = frames[..usize::from(n)]
            .iter()
            .map(|&f| baremetal_loader::locate(f as usize))
            .collect();
        names.join(" < ")
    }

    /// The thread's start routine (`ThreadQuerySetWin32StartAddress`), 0
    /// if unknown.
    fn start_address(thread: *mut c_void) -> usize {
        let mut start = 0usize;
        host!("ntdll.dll", "NtQueryInformationThread": extern "system" fn(*mut c_void, u32, *mut c_void, u32, *mut u32) -> i32)(
            thread,
            9,
            (&raw mut start).cast(),
            size_of::<usize>() as u32,
            std::ptr::null_mut(),
        );
        start
    }

    pub(super) fn suspend_thread(thread: *mut c_void) -> u32 {
        let start = start_address(thread);
        if !baremetal_loader::in_title_image(start) {
            static SPARED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = SPARED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::warn!(
                    n,
                    start = format_args!("{start:#x}"),
                    "the title asked to suspend a thread it did not make; left running"
                );
            }
            return 0;
        }
        host!("kernel32.dll", "SuspendThread": extern "system" fn(*mut c_void) -> u32)(thread)
    }
}

#[cfg(not(windows))]
mod host {
    use std::ffi::c_void;

    /// The system DLLs we serve (kernel32, the API sets, ucrt, ...) have no
    /// image here: they get a fake module handle, see `host_posix::fake_dll`.
    fn system_dll(name: &str) -> *mut c_void {
        #[cfg(target_os = "macos")]
        if let Some(handle) = crate::host_posix::fake_dll::handle(name) {
            return handle;
        }
        let _ = name;
        set_last_error(super::ERROR_MOD_NOT_FOUND);
        std::ptr::null_mut()
    }

    pub(super) fn get_module_handle_w(name: *const u16) -> *mut c_void {
        system_dll(&super::wide(name))
    }

    pub(super) fn get_module_handle_a(name: *const u8) -> *mut c_void {
        system_dll(&super::narrow(name))
    }

    pub(super) fn load_library_ex_a(name: *const u8, _: *mut c_void, _: u32) -> *mut c_void {
        if name.is_null() {
            set_last_error(super::ERROR_MOD_NOT_FOUND);
            return std::ptr::null_mut();
        }
        system_dll(&super::narrow(name))
    }

    pub(super) fn load_library_ex_w(name: *const u16, _: *mut c_void, _: u32) -> *mut c_void {
        if name.is_null() {
            set_last_error(super::ERROR_MOD_NOT_FOUND);
            return std::ptr::null_mut();
        }
        system_dll(&super::wide(name))
    }

    /// `C:\Windows\System32\<name>` for a fake module handle.
    fn system_path(_module: *mut c_void) -> Option<Vec<u16>> {
        #[cfg(target_os = "macos")]
        return crate::host_posix::fake_dll::path(_module);
        #[cfg(not(target_os = "macos"))]
        None
    }

    pub(super) fn format_title_path(path: &std::path::Path) -> String {
        #[cfg(target_os = "macos")]
        return crate::host_posix::files::win32_path(path);
        #[cfg(not(target_os = "macos"))]
        path.to_string_lossy().replace('/', "\\")
    }

    pub(super) fn get_module_file_name_w(module: *mut c_void, out: *mut u16, size: u32) -> u32 {
        match system_path(module) {
            Some(path) => super::copy_truncated(&path, super::title_buffer(out, size)),
            None => {
                set_last_error(super::ERROR_MOD_NOT_FOUND);
                0
            }
        }
    }

    pub(super) fn get_module_file_name_a(module: *mut c_void, out: *mut u8, size: u32) -> u32 {
        match system_path(module) {
            Some(path) => {
                let path: Vec<u8> = String::from_utf16_lossy(&path).into_bytes();
                super::copy_truncated(&path, super::title_buffer(out, size))
            }
            None => {
                set_last_error(super::ERROR_MOD_NOT_FOUND);
                0
            }
        }
    }

    pub(super) fn set_last_error(_code: u32) {
        #[cfg(target_os = "macos")]
        crate::host_posix::SetLastError(_code);
    }

    /// Exports of the title's own images (main executable and title DLLs) and fake system DLLs.
    pub(super) fn get_proc_address(_module: *mut c_void, _name: *const u8) -> *mut c_void {
        #[cfg(target_os = "macos")]
        {
            let symbol = if (_name as usize) < 0x1_0000 {
                baremetal_pe::ImportSymbol::Ordinal(_name as usize as u16)
            } else {
                baremetal_pe::ImportSymbol::Name {
                    hint: 0,
                    name: super::narrow(_name),
                }
            };
            let resolver = crate::runtime::NATIVE_TITLE_RESOLVER.get_or_init(Default::default);
            if let Some(res) = baremetal_loader::native::dll::resolve_mapped_export(
                _module as usize,
                &symbol,
                resolver,
            ) {
                use baremetal_loader::{Provenance, Resolution};
                return match res {
                    Resolution::Found {
                        address,
                        provenance: Provenance::Title,
                    } => address as *mut c_void,
                    Resolution::Found { address, .. } => super::title_callable(address),
                    Resolution::Missing => {
                        set_last_error(super::ERROR_PROC_NOT_FOUND);
                        std::ptr::null_mut()
                    }
                };
            }
            if let Some(found) = crate::host_posix::fake_dll::proc_address(_module, symbol) {
                return found;
            }
        }
        set_last_error(super::ERROR_MOD_NOT_FOUND);
        std::ptr::null_mut()
    }

    pub(super) fn free_library(_module: *mut c_void) -> i32 {
        #[cfg(target_os = "macos")]
        return i32::from(crate::host_posix::fake_dll::is_fake(_module));
        #[cfg(not(target_os = "macos"))]
        0
    }

    pub(super) fn disable_thread_library_calls(_module: *mut c_void) -> i32 {
        #[cfg(target_os = "macos")]
        {
            const ERROR_INVALID_HANDLE: u32 = 6;
            const ERROR_RING2_STACK_IN_USE: u32 = 207;
            match baremetal_loader::native::disable_thread_calls(_module as usize) {
                Some(true) => 1,
                Some(false) => {
                    set_last_error(ERROR_RING2_STACK_IN_USE);
                    0
                }
                None if crate::host_posix::fake_dll::is_fake(_module) => 1,
                None => {
                    set_last_error(ERROR_INVALID_HANDLE);
                    0
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        0
    }

    pub(super) fn exit(code: i32) -> ! {
        #[cfg(target_os = "macos")]
        crate::host_posix::ucrt::run_exit_handlers();
        std::process::exit(code)
    }

    pub(super) fn abort() -> ! {
        std::process::abort()
    }

    pub(super) fn terminate_process(_: *mut c_void, code: u32) -> i32 {
        std::process::exit(code as i32)
    }

    pub(super) fn set_unhandled_exception_filter(_: extern "system" fn(*const c_void) -> i32) {}

    pub(super) fn report_unhandled(_: *const c_void) {}

    pub(super) fn note_title_output(_: &str) {}

    pub(super) fn callers() -> String {
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        return baremetal_loader::native::dump::caller_locations().join(" < ");
        #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
        String::new()
    }

    pub(super) fn suspend_thread(_: *mut c_void) -> u32 {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A thread of ours (started outside any title image) is not stopped
    /// when the title asks to suspend it.
    #[test]
    #[cfg(windows)]
    fn threads_the_title_did_not_make_are_not_suspended() {
        use std::os::windows::io::AsRawHandle;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        static COUNT: AtomicU64 = AtomicU64::new(0);
        static STOP: AtomicBool = AtomicBool::new(false);
        let worker = std::thread::spawn(|| {
            while !STOP.load(Ordering::Relaxed) {
                COUNT.fetch_add(1, Ordering::Relaxed);
                std::hint::spin_loop();
            }
        });
        let handle = worker.as_raw_handle().cast();
        assert_eq!(SuspendThread(handle), 0);
        let before = COUNT.load(Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(COUNT.load(Ordering::Relaxed) > before, "it kept running");
        STOP.store(true, Ordering::Relaxed);
        worker.join().unwrap();
    }

    #[test]
    // The title names its images with Windows paths.
    fn title_images_report_their_original_path() {
        let base = 0x7000_0000_0000;
        runtime::set_image_path(base, std::path::Path::new(r"C:\title\game.exe"));
        let module = base as *mut c_void;
        let mut buf = [0xFFFFu16; 32];
        let n = GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32);
        assert_eq!(
            String::from_utf16_lossy(&buf[..n as usize]),
            r"C:\title\game.exe"
        );
        assert_eq!(buf[n as usize], 0);

        // Too small: truncated, NUL-terminated, the buffer size returned.
        let mut small = [0u8; 4];
        assert_eq!(GetModuleFileNameA(module, small.as_mut_ptr(), 4), 4);
        assert_eq!(&small, &[b'C', b':', b'\\', 0]);
    }

    /// The host clears the last error when the name fits (titles tell a
    /// truncated name from a whole one by it, also after a call that
    /// filled the buffer exactly); a title image's name does the same.
    #[cfg(windows)]
    #[test]
    fn a_module_name_that_fits_clears_the_last_error() {
        use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
        // SAFETY: reads this thread's last error.
        let last_error = || unsafe { GetLastError() };
        // SAFETY: sets this thread's last error.
        let stale = || unsafe { SetLastError(ERROR_INSUFFICIENT_BUFFER) };
        let (mut wide, mut narrow) = ([0u16; 512], [0u8; 512]);

        // What the host does, for one of its own modules.
        let kernel32 = host::get_module_handle_w(w("kernel32.dll").as_ptr());
        stale();
        assert_ne!(GetModuleFileNameW(kernel32, wide.as_mut_ptr(), 512), 0);
        assert_eq!(last_error(), 0, "the host, wide");
        stale();
        assert_ne!(GetModuleFileNameA(kernel32, narrow.as_mut_ptr(), 512), 0);
        assert_eq!(last_error(), 0, "the host, narrow");

        let base = 0x7200_0000_0000;
        runtime::set_image_path(base, std::path::Path::new(r"C:\title\game.exe"));
        let module = base as *mut c_void;
        // Too small: the error says so, as before.
        // SAFETY: this thread's last error.
        unsafe { SetLastError(0) };
        assert_eq!(GetModuleFileNameW(module, wide.as_mut_ptr(), 4), 4);
        assert_eq!(last_error(), ERROR_INSUFFICIENT_BUFFER);
        // Then with room, the way titles grow their buffer until it fits.
        assert_eq!(GetModuleFileNameW(module, wide.as_mut_ptr(), 512), 17);
        assert_eq!(last_error(), 0, "a title image, wide");
        stale();
        assert_eq!(GetModuleFileNameA(module, narrow.as_mut_ptr(), 512), 17);
        assert_eq!(last_error(), 0, "a title image, narrow");
        // An exact fit is whole too (17 characters and the NUL).
        stale();
        assert_eq!(GetModuleFileNameA(module, narrow.as_mut_ptr(), 18), 17);
        assert_eq!(last_error(), 0);
        assert_eq!(GetModuleFileNameA(module, narrow.as_mut_ptr(), 17), 17);
        assert_eq!(last_error(), ERROR_INSUFFICIENT_BUFFER);
    }

    fn w(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    #[cfg(windows)]
    #[test]
    fn host_lookups_by_name_get_our_overrides() {
        let kernel32 = GetModuleHandleW(w("kernel32.dll").as_ptr());
        assert!(!kernel32.is_null());
        let ours = crate::registry::lookup("kernel32.dll", "CreateFileW").unwrap();
        assert_eq!(
            GetProcAddress(kernel32, c"CreateFileW".as_ptr().cast()) as usize,
            ours
        );
        // A plain name stays the host's.
        let host = host::get_proc_address(kernel32, c"GetTickCount".as_ptr().cast());
        assert!(!host.is_null());
        assert_eq!(
            GetProcAddress(kernel32, c"GetTickCount".as_ptr().cast()),
            host
        );
        // Host DLLs outside the host policy do not exist for the title.
        assert!(LoadLibraryW(w("wininet.dll").as_ptr()).is_null());
        assert!(LoadLibraryA(c"C:\\Windows\\System32\\urlmon".as_ptr().cast()).is_null());
        assert!(GetModuleHandleW(w("WININET.DLL").as_ptr()).is_null());
        assert_eq!(
            // SAFETY: reads this thread's last error.
            unsafe { windows_sys::Win32::Foundation::GetLastError() },
            ERROR_MOD_NOT_FOUND
        );
        assert!(!LoadLibraryW(w("kernel32").as_ptr()).is_null());
        // By ordinal too (ws2_32 #4 is `connect`).
        let ws2 = LoadLibraryW(w("ws2_32.dll").as_ptr());
        assert_eq!(
            GetProcAddress(ws2, 4 as *const u8) as usize,
            crate::registry::lookup("ws2_32.dll", "connect").unwrap()
        );
    }

    #[test]
    // The title names its images with Windows paths.
    #[cfg(windows)]
    fn title_dlls_and_pseudo_modules_are_found_by_name() {
        let base = 0x7100_0000_0000usize;
        runtime::set_image_path(base, std::path::Path::new(r"C:\title\Mapped.dll"));
        runtime::set_title_dll_loader(Box::new(|file| match file {
            "late.dll" => Ok(Some(0x7200_0000_0000)),
            "broken.dll" => Err("bad image".into()),
            _ => Ok(None),
        }));
        let mapped = base as *mut c_void;
        assert_eq!(GetModuleHandleW(w("MAPPED").as_ptr()), mapped);
        assert_eq!(GetModuleHandleA(c"sub\\mapped.dll".as_ptr().cast()), mapped);
        assert_eq!(LoadLibraryW(w("mapped.dll").as_ptr()), mapped);
        assert_eq!(FreeLibrary(mapped), 1, "title images stay loaded");

        // Not mapped yet: `LoadLibrary` maps it, `GetModuleHandle` does not.
        assert!(GetModuleHandleW(w("late.dll").as_ptr()).is_null());
        assert_eq!(
            LoadLibraryA(c"late".as_ptr().cast()) as usize,
            0x7200_0000_0000
        );
        assert!(LoadLibraryA(c"broken.dll".as_ptr().cast()).is_null());
        // As data it runs no code, so the host loads it (and finds nothing).
        let data = LoadLibraryExW(w("late.dll").as_ptr(), std::ptr::null_mut(), 0x2);
        assert_ne!(data as usize, 0x7200_0000_0000);

        let runtime = LoadLibraryA(c"xgameruntime.dll".as_ptr().cast());
        assert!(!runtime.is_null());
        assert_eq!(GetModuleHandleW(w("XGameRuntime.dll").as_ptr()), runtime);
    }

    /// No buffer: nothing written, the error says it was too small.
    #[test]
    fn a_title_image_name_into_no_buffer() {
        let base = 0x7300_0000_0000;
        runtime::set_image_path(base, std::path::Path::new(r"C:\title\game.exe"));
        let module = base as *mut c_void;
        assert_eq!(GetModuleFileNameW(module, std::ptr::null_mut(), 0), 0);
        assert_eq!(GetModuleFileNameA(module, std::ptr::null_mut(), 0), 0);
        #[cfg(windows)]
        {
            // SAFETY: reads this thread's last error.
            let last = unsafe { windows_sys::Win32::Foundation::GetLastError() };
            assert_eq!(last, ERROR_INSUFFICIENT_BUFFER);
        }
    }

    #[test]
    fn null_load_library_and_pseudo_module_ordinals_behave_safely() {
        assert!(LoadLibraryA(std::ptr::null()).is_null());
        assert!(LoadLibraryW(std::ptr::null()).is_null());
        assert!(LoadLibraryExA(std::ptr::null(), std::ptr::null_mut(), 0).is_null());
        assert!(LoadLibraryExW(std::ptr::null(), std::ptr::null_mut(), 0).is_null());

        let gameinput = LoadLibraryA(c"gameinput.dll".as_ptr().cast());
        assert!(!gameinput.is_null());
        assert!(GetProcAddress(gameinput, std::ptr::null()).is_null());
        assert!(!GetProcAddress(gameinput, std::ptr::without_provenance(1)).is_null());
        assert!(GetProcAddress(gameinput, std::ptr::without_provenance(2)).is_null());
    }

    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    #[test]
    fn native_module_paths_main_exports_dbghelp_and_callers() {
        use baremetal_loader::native::{NativeImage, bridge};
        use baremetal_pe::layout::dir;
        use std::sync::atomic::{AtomicPtr, Ordering};

        // The mapped image enables bridges process-wide. Other tests call host tables directly.
        const CHILD: &str = "TEST_NATIVE_MODULE_PATHS_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "modules::kernel::tests::native_module_paths_main_exports_dbghelp_and_callers",
                ])
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success(), "native module test child: {status}");
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let pkg = std::path::absolute(dir.path()).unwrap();
        crate::host_posix::files::mount_at('W', &pkg);

        // Build a minimal relocatable PE32+ executable exporting `D3D12SDKVersion` (ordinal 1)
        // at RVA 0x1050 (`614u32`) and a tiny win64 function at RVA 0x1000 that calls its `rcx`
        // callback through `sub rsp, 0x28; call rcx; add rsp, 0x28; ret` (with unwind info at 0x1100).
        let mut pe = vec![0u8; 0x600];
        let put16 = |d: &mut [u8], at: usize, v: u16| d[at..at + 2].copy_from_slice(&v.to_le_bytes());
        let put32 = |d: &mut [u8], at: usize, v: u32| d[at..at + 4].copy_from_slice(&v.to_le_bytes());
        let put64 = |d: &mut [u8], at: usize, v: u64| d[at..at + 8].copy_from_slice(&v.to_le_bytes());
        pe[0..2].copy_from_slice(b"MZ");
        put32(&mut pe, 0x3C, 0x40);
        pe[0x40..0x44].copy_from_slice(b"PE\0\0");
        put16(&mut pe, 0x44, baremetal_pe::MACHINE_AMD64);
        put16(&mut pe, 0x46, 1);
        put16(&mut pe, 0x54, 240);
        put16(&mut pe, 0x56, 0x0022); // executable (not DLL)
        let opt = 0x58;
        put16(&mut pe, opt, 0x20B);
        put32(&mut pe, opt + 16, 0x1000);
        put64(&mut pe, opt + 24, 0x1_4000_0000);
        put32(&mut pe, opt + 32, 0x1000);
        put32(&mut pe, opt + 36, 0x200);
        put32(&mut pe, opt + 56, 0x2000);
        put32(&mut pe, opt + 60, 0x200);
        put32(&mut pe, opt + 108, 16);
        put32(&mut pe, opt + 112, 0x1080); // IMAGE_DIRECTORY_ENTRY_EXPORT (0)
        put32(&mut pe, opt + 112 + 4, 0x60);
        put32(&mut pe, opt + 112 + dir::EXCEPTION * 8, 0x1100);
        put32(&mut pe, opt + 112 + dir::EXCEPTION * 8 + 4, 12);
        put32(&mut pe, opt + 112 + dir::BASERELOC * 8, 0x1140);
        put32(&mut pe, opt + 112 + dir::BASERELOC * 8 + 4, 8);
        let sec = opt + 240;
        pe[sec..sec + 5].copy_from_slice(b".text");
        put32(&mut pe, sec + 8, 0x400);
        put32(&mut pe, sec + 12, 0x1000);
        put32(&mut pe, sec + 16, 0x400);
        put32(&mut pe, sec + 20, 0x200);
        put32(&mut pe, sec + 36, 0x6000_0020); // READ | EXECUTE

        // RVA 0x1000 (file 0x200): `sub rsp, 0x28; call rcx; add rsp, 0x28; ret`
        pe[0x200..0x20B].copy_from_slice(&[0x48, 0x83, 0xEC, 0x28, 0xFF, 0xD1, 0x48, 0x83, 0xC4, 0x28, 0xC3]);
        put32(&mut pe, 0x250, 614); // D3D12SDKVersion at RVA 0x1050

        // Export directory at RVA 0x1080 (file 0x280): 1 export `D3D12SDKVersion` -> RVA 0x1050.
        put32(&mut pe, 0x28C, 0x10C0); // Name RVA
        put32(&mut pe, 0x290, 1); // OrdinalBase = 1
        put32(&mut pe, 0x294, 1); // NumberOfFunctions = 1
        put32(&mut pe, 0x298, 1); // NumberOfNames = 1
        put32(&mut pe, 0x29C, 0x10AC); // AddressOfFunctions
        put32(&mut pe, 0x2A0, 0x10B0); // AddressOfNames
        put32(&mut pe, 0x2A4, 0x10B4); // AddressOfNameOrdinals
        put32(&mut pe, 0x2AC, 0x1050); // functions[0] = 0x1050
        put32(&mut pe, 0x2B0, 0x10CA); // names[0] = "D3D12SDKVersion"
        put16(&mut pe, 0x2B4, 0); // ordinals[0] = 0
        pe[0x2C0..0x2C9].copy_from_slice(b"Game.exe\0");
        pe[0x2CA..0x2DA].copy_from_slice(b"D3D12SDKVersion\0");

        // RUNTIME_FUNCTION at RVA 0x1100 (file 0x300), UNWIND_INFO at RVA 0x1110 (file 0x310)
        // for `sub rsp, 0x28` (UWOP_ALLOC_SMALL, info = 4 -> (4+1)*8 = 0x28).
        put32(&mut pe, 0x300, 0x1000);
        put32(&mut pe, 0x304, 0x100B);
        put32(&mut pe, 0x308, 0x1110);
        pe[0x310..0x316].copy_from_slice(&[0x01, 0x04, 0x01, 0x00, 0x04, 0x42]);
        put32(&mut pe, 0x340, 0x1000);
        put32(&mut pe, 0x344, 8);

        let image = NativeImage::map(&pe, None).unwrap();
        image.finalize().unwrap();
        let prev_main = runtime::main_image();
        runtime::set_main_image(image.base());
        runtime::set_image_path(image.base(), &pkg.join("Game.exe"));

        // 1. `GetModuleFileNameW(NULL)` / `GetModuleFileNameA(NULL)` translate through mounted `W:`.
        let mut wbuf = [0u16; 64];
        crate::host_posix::SetLastError(ERROR_INSUFFICIENT_BUFFER);
        let len = GetModuleFileNameW(std::ptr::null_mut(), wbuf.as_mut_ptr(), wbuf.len() as u32);
        assert_eq!(String::from_utf16_lossy(&wbuf[..len as usize]), r"W:\Game.exe");
        assert_eq!(crate::host_posix::GetLastError(), 0);
        let mut abuf = [0u8; 64];
        let len_a = GetModuleFileNameA(image.base() as *mut c_void, abuf.as_mut_ptr(), abuf.len() as u32);
        assert_eq!(&abuf[..len_a as usize], br"W:\Game.exe");

        // Invalid module handle sets ERROR_MOD_NOT_FOUND (126).
        crate::host_posix::SetLastError(0);
        assert_eq!(GetModuleFileNameW(0xDEAD as *mut c_void, wbuf.as_mut_ptr(), 64), 0);
        assert_eq!(crate::host_posix::GetLastError(), ERROR_MOD_NOT_FOUND);

        // 2. `GetProcAddress` resolves exports of the main executable (`NULL` or `GetModuleHandleW(NULL)`).
        let sdk_ver = GetProcAddress(std::ptr::null_mut(), c"D3D12SDKVersion".as_ptr().cast());
        assert_eq!(sdk_ver as usize, image.base() + 0x1050);
        assert_eq!(unsafe { *(sdk_ver as *const u32) }, 614);
        assert_eq!(
            GetProcAddress(GetModuleHandleW(std::ptr::null()), std::ptr::without_provenance(1)),
            sdk_ver
        );
        crate::host_posix::SetLastError(0);
        assert!(GetProcAddress(std::ptr::null_mut(), c"NoSuchExport".as_ptr().cast()).is_null());
        assert_eq!(crate::host_posix::GetLastError(), ERROR_PROC_NOT_FOUND);
        crate::host_posix::SetLastError(0);
        assert!(GetProcAddress(0xDEAD as *mut c_void, c"Anything".as_ptr().cast()).is_null());
        assert_eq!(crate::host_posix::GetLastError(), ERROR_MOD_NOT_FOUND);

        // 3. `dbghelp.dll!MiniDumpWriteDump` resolves without warning and writes a minidump to the
        //    title's file (#10); an invalid handle fails with ERROR_INVALID_HANDLE (6).
        let dbghelp = LoadLibraryW(w("dbghelp.dll").as_ptr());
        assert!(!dbghelp.is_null());
        let minidump = GetProcAddress(dbghelp, c"MiniDumpWriteDump".as_ptr().cast());
        assert!(!minidump.is_null());
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const CREATE_ALWAYS: u32 = 2;
        let file = crate::host_posix::files::CreateFileW(
            w(r"W:\crash.dmp").as_ptr(),
            GENERIC_WRITE,
            0,
            std::ptr::null(),
            CREATE_ALWAYS,
            0,
            std::ptr::null_mut(),
        );
        assert_ne!(file as isize, -1);
        // MINIDUMP_EXCEPTION_INFORMATION (pack 4) -> EXCEPTION_POINTERS -> a record and a context.
        let mut record = [0u8; 152];
        record[..4].copy_from_slice(&0xC000_0005u32.to_le_bytes());
        let context = [0x5Au8; 1232];
        let pointers = [record.as_ptr() as u64, context.as_ptr() as u64];
        let mut info = [0u8; 16];
        info[..4].copy_from_slice(&7u32.to_le_bytes());
        info[4..12].copy_from_slice(&(pointers.as_ptr() as u64).to_le_bytes());
        // SAFETY: MiniDumpWriteDump's seven arguments; the pointers outlive the call.
        let ret = unsafe { bridge::call_win64(minidump as usize, &[0, 0, file as u64, 0, info.as_ptr() as u64, 0, 0]) };
        assert_eq!(ret as u32, 1);
        assert_eq!(crate::host_posix::CloseHandle(file), 1);
        let dump = std::fs::read(pkg.join("crash.dmp")).unwrap();
        assert_eq!(&dump[..4], b"MDMP");
        assert_eq!(u32::from_le_bytes(dump[8..12].try_into().unwrap()), 2, "system information and exception streams");
        assert!(dump.windows(1232).any(|c| c == context), "the thread's context is in the dump");
        crate::host_posix::SetLastError(0);
        // SAFETY: as above, with no file.
        let ret = unsafe { bridge::call_win64(minidump as usize, &[0, 0, 0xDEAD, 0, 0, 0, 0]) };
        assert_eq!(ret as u32, 0);
        assert_eq!(crate::host_posix::GetLastError(), 6);

        // 4. `DisableThreadLibraryCalls` accepts fake DLLs and TLS-free images, rejects invalid handles.
        assert_eq!(DisableThreadLibraryCalls(dbghelp), 1);
        assert_eq!(DisableThreadLibraryCalls(image.base() as *mut c_void), 1);
        crate::host_posix::SetLastError(0);
        assert_eq!(DisableThreadLibraryCalls(0xDEAD as *mut c_void), 0);
        assert_eq!(crate::host_posix::GetLastError(), 6);

        // 5. An exposed method table bridges the call, and `host::callers()` unwinds to the image.
        static SEEN_CALLERS: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
        extern "C" fn capture_callers() -> u64 {
            *SEEN_CALLERS.lock().unwrap() = super::host::callers();
            0x99
        }
        let methods = [capture_callers as *const ()];
        let object = AtomicPtr::new(methods.as_ptr().cast_mut());
        // SAFETY: the live object starts with an AtomicPtr to the one-slot method table.
        unsafe { crate::title::expose(&raw const object, methods.len(), "test method table") };
        let table = object.load(Ordering::Acquire).cast_const();
        assert!(bridge::is_bridged(table), "the mapped title must receive a bridged table");
        // SAFETY: the bridge's table contains the entry for `capture_callers`.
        let stub = unsafe { *table } as u64;
        // SAFETY: the fixture entry takes one argument and calls it as a Windows function.
        let r = unsafe { bridge::call_win64(image.base() + 0x1000, &[stub]) };
        assert_eq!(r, 0x99);
        let chain = SEEN_CALLERS.lock().unwrap().clone();
        assert!(chain.contains("image+0x1006"), "unexpected caller chain: {chain}");

        runtime::forget_image(image.base());
        runtime::set_main_image(prev_main.unwrap_or(0));
        // SAFETY: no title code remains running in `image`.
        unsafe { image.unmap() };
    }
}
