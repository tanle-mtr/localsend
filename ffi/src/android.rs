//! JNI bridge for the Android Compose client. Mirrors the C ABI contract:
//! all strings are UTF-8 JSON, events are polled, return codes match `LS_*`.

use crate::LsRuntime;
use jni::objects::JString;
use jni::sys::{jint, jlong, jstring};
use jni::JNIEnv;
use localsend_runtime::{ReceiveDecision, Runtime};
use std::path::PathBuf;

fn read_java_string(env: &mut JNIEnv, value: &JString) -> Option<String> {
    if value.is_null() {
        return None;
    }
    env.get_string(value)
        .ok()
        .map(|s| s.to_string_lossy().into_owned())
}

fn new_java_string(env: &mut JNIEnv, value: &str) -> jstring {
    match env.new_string(value) {
        Ok(s) => s.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

unsafe fn runtime_from_jlong(handle: jlong) -> Option<&'static LsRuntime> {
    if handle == 0 {
        return None;
    }
    unsafe { (handle as *mut LsRuntime).as_ref() }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_localsend_nativeapp_Ffi_nativeStart(
    mut env: JNIEnv,
    _class: jni::JClass,
    config_dir: JString,
    alias: JString,
    port: jint,
    destination: JString,
    device_kind: jint,
) -> jlong {
    let Some(dir) = read_java_string(&mut env, &config_dir) else {
        return 0;
    };
    let mut options = localsend_runtime::Options::new(PathBuf::from(dir));
    options.alias = read_java_string(&mut env, &alias).filter(|s| !s.is_empty());
    if port > 0 && port <= u16::MAX as i32 {
        options.port = Some(port as u16);
    }
    options.destination = read_java_string(&mut env, &destination)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    options.device_kind = match device_kind {
        1 => localsend_runtime::DeviceKind::Mobile,
        2 => localsend_runtime::DeviceKind::Headless,
        _ => localsend_runtime::DeviceKind::Desktop,
    };
    match Runtime::start(options) {
        Ok(inner) => Box::into_raw(Box::new(LsRuntime { inner })) as jlong,
        Err(err) => {
            crate::set_error(format!("{err:#}"));
            0
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_org_localsend_nativeapp_Ffi_nativeStop(
    _env: JNIEnv,
    _class: jni::JClass,
    handle: jlong,
) {
    if handle != 0 {
        unsafe { drop(Box::from_raw(handle as *mut LsRuntime)) };
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_localsend_nativeapp_Ffi_nativePollEvents(
    mut env: JNIEnv,
    _class: jni::JClass,
    handle: jlong,
    max: jint,
) -> jstring {
    let Some(rt) = (unsafe { runtime_from_jlong(handle) }) else {
        return new_java_string(&mut env, "[]");
    };
    let events = rt.inner.poll_events(max.clamp(1, 128) as usize);
    let json = serde_json::to_string(&events).unwrap_or_else(|_| "[]".to_string());
    new_java_string(&mut env, &json)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_localsend_nativeapp_Ffi_nativeStatus(
    mut env: JNIEnv,
    _class: jni::JClass,
    handle: jlong,
) -> jstring {
    let Some(rt) = (unsafe { runtime_from_jlong(handle) }) else {
        return std::ptr::null_mut();
    };
    new_java_string(&mut env, &rt.inner.status_json())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_localsend_nativeapp_Ffi_nativeSendFiles(
    mut env: JNIEnv,
    _class: jni::JClass,
    handle: jlong,
    fingerprint: JString,
    paths_json: JString,
) -> jint {
    let Some(rt) = (unsafe { runtime_from_jlong(handle) }) else {
        return -1;
    };
    let (Some(fp), Some(json)) = (
        read_java_string(&mut env, &fingerprint),
        read_java_string(&mut env, &paths_json),
    ) else {
        return -2;
    };
    let Ok(paths) = serde_json::from_str::<Vec<String>>(&json) else {
        crate::set_error("paths_json is not a JSON string array");
        return -4;
    };
    match rt.inner.send_files(&fp, paths) {
        Ok(()) => 0,
        Err(err) => {
            crate::set_error(format!("{err:#}"));
            -3
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_localsend_nativeapp_Ffi_nativeSendText(
    mut env: JNIEnv,
    _class: jni::JClass,
    handle: jlong,
    fingerprint: JString,
    text: JString,
) -> jint {
    let Some(rt) = (unsafe { runtime_from_jlong(handle) }) else {
        return -1;
    };
    let (Some(fp), Some(text)) = (
        read_java_string(&mut env, &fingerprint),
        read_java_string(&mut env, &text),
    ) else {
        return -2;
    };
    match rt.inner.send_text(&fp, text) {
        Ok(()) => 0,
        Err(err) => {
            crate::set_error(format!("{err:#}"));
            -3
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_localsend_nativeapp_Ffi_nativeDecideReceive(
    mut env: JNIEnv,
    _class: jni::JClass,
    handle: jlong,
    session_id: JString,
    decision: jint,
) -> jint {
    let Some(rt) = (unsafe { runtime_from_jlong(handle) }) else {
        return -1;
    };
    let Some(sid) = read_java_string(&mut env, &session_id) else {
        return -2;
    };
    let Some(decision) = ReceiveDecision::from_u8(decision as u8) else {
        return -2;
    };
    match rt.inner.decide_receive(&sid, decision) {
        Ok(()) => 0,
        Err(err) => {
            crate::set_error(format!("{err:#}"));
            -3
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_localsend_nativeapp_Ffi_nativePairDevice(
    mut env: JNIEnv,
    _class: jni::JClass,
    handle: jlong,
    fingerprint: JString,
) -> jint {
    let Some(rt) = (unsafe { runtime_from_jlong(handle) }) else {
        return -1;
    };
    let Some(fp) = read_java_string(&mut env, &fingerprint) else {
        return -2;
    };
    match rt.inner.pair_device(fp) {
        Ok(()) => 0,
        Err(err) => {
            crate::set_error(format!("{err:#}"));
            -3
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_localsend_nativeapp_Ffi_nativeLastError(
    mut env: JNIEnv,
    _class: jni::JClass,
) -> jstring {
    let text = crate::LAST_ERROR.with(|slot| slot.borrow().clone());
    if text.is_empty() {
        std::ptr::null_mut()
    } else {
        new_java_string(&mut env, &text)
    }
}
