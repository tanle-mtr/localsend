//! C ABI exposed to the native Windows / macOS / Linux / Android / iOS clients.
//!
//! Contract (identical on every platform):
//! - `ls_start` returns an opaque pointer, or NULL on failure (see `ls_last_error`).
//! - Every function returning `*mut c_char` returns a NUL-terminated UTF-8 string
//!   that MUST be released with `ls_free_string`.
//! - Return codes: `0` = success, `-1` = null argument, `-2` = invalid UTF-8,
//!   `-3` = runtime error, `-4` = invalid JSON.
//! - `ls_poll_events` returns a JSON array; hosts poll it on a timer (~100-250 ms).

#[cfg(target_os = "android")]
mod android;

use localsend_runtime::{DeviceKind, Options, ReceiveDecision, Runtime};
use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char};

thread_local! {
    static LAST_ERROR: RefCell<String> = const { RefCell::new(String::new()) };
}

pub struct LsRuntime {
    inner: Runtime,
}

fn set_error(message: impl Into<String>) {
    LAST_ERROR.with(|slot| *slot.borrow_mut() = message.into());
}

unsafe fn read_str(ptr: *const c_char) -> Option<&'static str> {
    if ptr.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(ptr) }.to_str().ok()
}

fn to_c_string(value: String) -> *mut c_char {
    match CString::new(value) {
        Ok(s) => s.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// Starts the LocalSend runtime. `alias`, `destination` and `device_kind`
/// may be NULL / 0 for defaults. `device_kind`: 0 = desktop, 1 = mobile, 2 = headless.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ls_start(
    config_dir: *const c_char,
    alias: *const c_char,
    port: u16,
    destination: *const c_char,
    device_kind: u8,
) -> *mut LsRuntime {
    let Some(dir) = (unsafe { read_str(config_dir) }) else {
        set_error("config_dir is null or invalid UTF-8");
        return std::ptr::null_mut();
    };
    let mut options = Options::new(std::path::PathBuf::from(dir));
    options.alias = unsafe { read_str(alias) }
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if port > 0 {
        options.port = Some(port);
    }
    options.destination = unsafe { read_str(destination) }
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from);
    options.device_kind = match device_kind {
        1 => DeviceKind::Mobile,
        2 => DeviceKind::Headless,
        _ => DeviceKind::Desktop,
    };
    match Runtime::start(options) {
        Ok(inner) => Box::into_raw(Box::new(LsRuntime { inner })),
        Err(err) => {
            set_error(format!("{err:#}"));
            std::ptr::null_mut()
        }
    }
}

/// Stops the runtime and frees its handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ls_stop(ptr: *mut LsRuntime) {
    if !ptr.is_null() {
        unsafe { drop(Box::from_raw(ptr)) };
    }
}

/// Polls up to `max` queued events as a JSON array string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ls_poll_events(ptr: *mut LsRuntime, max: i32) -> *mut c_char {
    let Some(handle) = (unsafe { ptr.as_ref() }) else {
        return to_c_string("[]".to_string());
    };
    let count = max.clamp(1, 128) as usize;
    let events = handle.inner.poll_events(count);
    match serde_json::to_string(&events) {
        Ok(text) => to_c_string(text),
        Err(err) => {
            set_error(format!("{err}"));
            std::ptr::null_mut()
        }
    }
}

/// Full status snapshot as JSON: alias, fingerprint, port, destination, devices, transfers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ls_status(ptr: *mut LsRuntime) -> *mut c_char {
    let Some(handle) = (unsafe { ptr.as_ref() }) else {
        return std::ptr::null_mut();
    };
    to_c_string(handle.inner.status_json())
}

/// Discovered device list as a JSON array.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ls_devices(ptr: *mut LsRuntime) -> *mut c_char {
    let Some(handle) = (unsafe { ptr.as_ref() }) else {
        return to_c_string("[]".to_string());
    };
    to_c_string(handle.inner.devices_json())
}

/// Sends files. `paths_json` is a JSON array of absolute file paths.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ls_send_files(
    ptr: *mut LsRuntime,
    fingerprint: *const c_char,
    paths_json: *const c_char,
) -> i32 {
    let Some(handle) = (unsafe { ptr.as_ref() }) else {
        return -1;
    };
    let (Some(fp), Some(json)) = (
        unsafe { read_str(fingerprint) },
        unsafe { read_str(paths_json) },
    ) else {
        return -2;
    };
    let Ok(paths) = serde_json::from_str::<Vec<String>>(json) else {
        set_error("paths_json is not a JSON string array");
        return -4;
    };
    match handle.inner.send_files(fp, paths) {
        Ok(()) => 0,
        Err(err) => {
            set_error(format!("{err:#}"));
            -3
        }
    }
}

/// Sends a text message to a device.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ls_send_text(
    ptr: *mut LsRuntime,
    fingerprint: *const c_char,
    text: *const c_char,
) -> i32 {
    let Some(handle) = (unsafe { ptr.as_ref() }) else {
        return -1;
    };
    let (Some(fp), Some(text)) = (
        unsafe { read_str(fingerprint) },
        unsafe { read_str(text) },
    ) else {
        return -2;
    };
    match handle.inner.send_text(fp, text.to_string()) {
        Ok(()) => 0,
        Err(err) => {
            set_error(format!("{err:#}"));
            -3
        }
    }
}

/// Answers an incoming `receive_request`. `decision`: 1 = accept, 2 = decline, 3 = accept and pair.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ls_decide_receive(
    ptr: *mut LsRuntime,
    session_id: *const c_char,
    decision: u8,
) -> i32 {
    let Some(handle) = (unsafe { ptr.as_ref() }) else {
        return -1;
    };
    let Some(session_id) = (unsafe { read_str(session_id) }) else {
        return -2;
    };
    let Some(decision) = ReceiveDecision::from_u8(decision) else {
        set_error("invalid decision");
        return -2;
    };
    match handle.inner.decide_receive(session_id, decision) {
        Ok(()) => 0,
        Err(err) => {
            set_error(format!("{err:#}"));
            -3
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ls_cancel_send(ptr: *mut LsRuntime) -> i32 {
    let Some(handle) = (unsafe { ptr.as_ref() }) else {
        return -1;
    };
    match handle.inner.cancel_send() {
        Ok(()) => 0,
        Err(err) => {
            set_error(format!("{err:#}"));
            -3
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ls_pair_device(ptr: *mut LsRuntime, fingerprint: *const c_char) -> i32 {
    let Some(handle) = (unsafe { ptr.as_ref() }) else {
        return -1;
    };
    let Some(fp) = (unsafe { read_str(fingerprint) }) else {
        return -2;
    };
    match handle.inner.pair_device(fp.to_string()) {
        Ok(()) => 0,
        Err(err) => {
            set_error(format!("{err:#}"));
            -3
        }
    }
}

/// Last error message on the calling thread, or NULL if none.
#[unsafe(no_mangle)]
pub extern "C" fn ls_last_error() -> *mut c_char {
    LAST_ERROR.with(|slot| {
        let text = slot.borrow();
        if text.is_empty() {
            std::ptr::null_mut()
        } else {
            to_c_string(text.clone())
        }
    })
}

/// Frees any string returned by this library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ls_free_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe { drop(CString::from_raw(ptr)) };
    }
}
