//! The functions of `mfplat.dll` the player needs, resolved at run time. Windows N editions without the Media Feature
//! Pack have no `mfplat.dll`: a static import (the `windows` crate functions) would keep the whole app from starting.

use std::ffi::{CStr, c_void};
use std::io;
use std::sync::OnceLock;

use windows::Win32::Media::MediaFoundation::{IMFAttributes, IMFByteStream, IMFDXGIDeviceManager};
use windows::Win32::System::Com::IStream;
use windows::core::{Error, HRESULT, Interface, Result};

use crate::wic::availability::native::load_proc;

/// `HRESULT_FROM_WIN32(ERROR_MOD_NOT_FOUND)`.
const NOT_AVAILABLE: HRESULT = HRESULT(0x8007_007E_u32 as i32);

// The signatures of mfapi.h / mfidl.h (`STDAPI`: `HRESULT`, `extern "system"`).
type StartupFn = unsafe extern "system" fn(version: u32, flags: u32) -> HRESULT;
type ShutdownFn = unsafe extern "system" fn() -> HRESULT;
type CreateDxgiDeviceManagerFn =
    unsafe extern "system" fn(token: *mut u32, manager: *mut Option<IMFDXGIDeviceManager>) -> HRESULT;
type CreateAttributesFn = unsafe extern "system" fn(attributes: *mut Option<IMFAttributes>, size: u32) -> HRESULT;
type CreateByteStreamOnStreamFn =
    unsafe extern "system" fn(stream: *mut c_void, byte_stream: *mut Option<IMFByteStream>) -> HRESULT;

#[derive(Debug, Clone, Copy)]
struct Api {
    startup: StartupFn,
    shutdown: ShutdownFn,
    create_dxgi_device_manager: CreateDxgiDeviceManagerFn,
    create_attributes: CreateAttributesFn,
    create_byte_stream_on_stream: CreateByteStreamOnStreamFn,
}

fn load(dll: &str) -> io::Result<Api> {
    let proc = |name: &CStr| load_proc(dll, name);
    let startup = proc(c"MFStartup")?;
    let shutdown = proc(c"MFShutdown")?;
    let manager = proc(c"MFCreateDXGIDeviceManager")?;
    let attributes = proc(c"MFCreateAttributes")?;
    let byte_stream = proc(c"MFCreateMFByteStreamOnStream")?;
    Ok(Api {
        // SAFETY: the export `MFStartup` has the signature of `StartupFn` (mfapi.h).
        startup: unsafe { std::mem::transmute::<*mut c_void, StartupFn>(startup) },
        // SAFETY: `MFShutdown` has the signature of `ShutdownFn` (mfapi.h).
        shutdown: unsafe { std::mem::transmute::<*mut c_void, ShutdownFn>(shutdown) },
        // SAFETY: `MFCreateDXGIDeviceManager` (mfapi.h); `Option` of an interface is one nullable pointer.
        create_dxgi_device_manager: unsafe { std::mem::transmute::<*mut c_void, CreateDxgiDeviceManagerFn>(manager) },
        // SAFETY: `MFCreateAttributes` (mfapi.h); the out type as above.
        create_attributes: unsafe { std::mem::transmute::<*mut c_void, CreateAttributesFn>(attributes) },
        // SAFETY: `MFCreateMFByteStreamOnStream` (mfidl.h); `IStream*` and the out type as above.
        create_byte_stream_on_stream: unsafe {
            std::mem::transmute::<*mut c_void, CreateByteStreamOnStreamFn>(byte_stream)
        },
    })
}

fn api() -> Result<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| load("mfplat.dll").ok())
        .as_ref()
        .ok_or_else(|| Error::from(NOT_AVAILABLE))
}

/// `MFStartup`; an `Err` also when `mfplat.dll` or one of the functions of this module is missing.
pub(super) fn startup(version: u32, flags: u32) -> Result<()> {
    let api = api()?;
    // SAFETY: a resolved export; no pointers.
    unsafe { (api.startup)(version, flags) }.ok()
}

pub(super) fn shutdown() -> Result<()> {
    let api = api()?;
    // SAFETY: a resolved export without arguments.
    unsafe { (api.shutdown)() }.ok()
}

pub(super) fn create_dxgi_device_manager(token: &mut u32, manager: &mut Option<IMFDXGIDeviceManager>) -> Result<()> {
    let api = api()?;
    // SAFETY: both out pointers come from exclusive references that outlive the call.
    unsafe { (api.create_dxgi_device_manager)(token, manager) }.ok()
}

pub(super) fn create_attributes(attributes: &mut Option<IMFAttributes>, size: u32) -> Result<()> {
    let api = api()?;
    // SAFETY: the out pointer comes from an exclusive reference that outlives the call.
    unsafe { (api.create_attributes)(attributes, size) }.ok()
}

/// The byte stream takes its own reference of `stream`.
pub(super) fn create_byte_stream_on_stream(stream: &IStream) -> Result<IMFByteStream> {
    let api = api()?;
    let mut byte_stream = None;
    // SAFETY: `stream` is a live COM object; the out pointer is a local that outlives the call.
    unsafe { (api.create_byte_stream_on_stream)(stream.as_raw(), &mut byte_stream) }.ok()?;
    byte_stream.ok_or_else(|| Error::from(windows::Win32::Foundation::E_FAIL))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_library_or_function_is_an_err() {
        assert!(load("pr_no_such_library_mfplat.dll").is_err());
        let e = load("kernel32.dll").expect_err("must fail");
        assert!(e.to_string().contains("MFStartup"), "{e}");
    }

    #[test]
    fn real_mfplat_resolves() {
        // Present on every desktop Windows except N editions without the Media Feature Pack.
        assert!(load("mfplat.dll").is_ok());
    }
}
