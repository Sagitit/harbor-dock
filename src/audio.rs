//! Sound devices: the speakers and microphones Windows has, which one is in use, switching
//! between them, and the microphone's level (the speakers' level is in `status`).

// Windows names the methods of its sound interface in its own style.
#![allow(non_snake_case)]

use std::ffi::c_void;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
use windows::core::*;

/// A speaker or microphone: Windows' id for it and its name.
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
}

/// The device's friendly name ("Speakers (Realtek Audio)").
const FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };

fn flow(mic: bool) -> EDataFlow {
    if mic { eCapture } else { eRender }
}

fn enumerator() -> Option<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok() }
}

fn id_of(d: &IMMDevice) -> Option<String> {
    unsafe {
        let p = d.GetId().ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const c_void));
        s
    }
}

fn name_of(d: &IMMDevice) -> Option<String> {
    unsafe {
        let store = d.OpenPropertyStore(STGM_READ).ok()?;
        let v = store.GetValue(&FRIENDLY_NAME).ok()?;
        let p = PropVariantToStringAlloc(&v).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const c_void));
        s
    }
}

/// The speakers (or microphones, `mic`) that are plugged in and on.
pub fn devices(mic: bool) -> Vec<Device> {
    let Some(e) = enumerator() else { return Vec::new() };
    let mut out = Vec::new();
    unsafe {
        let Ok(list) = e.EnumAudioEndpoints(flow(mic), DEVICE_STATE_ACTIVE) else { return out };
        for i in 0..list.GetCount().unwrap_or(0) {
            let Ok(d) = list.Item(i) else { continue };
            if let (Some(id), Some(name)) = (id_of(&d), name_of(&d)) {
                out.push(Device { id, name });
            }
        }
    }
    out
}

/// The id of the speakers (or microphone) in use now.
pub fn current(mic: bool) -> Option<String> {
    let e = enumerator()?;
    unsafe { id_of(&e.GetDefaultAudioEndpoint(flow(mic), eConsole).ok()?) }
}

/// Windows' own way of choosing the sound device (what its sound settings use). It isn't in
/// Windows' published headers, but has been the same since Windows 7.
#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    fn GetMixFormat(&self, id: PCWSTR, format: *mut *mut c_void) -> HRESULT;
    fn GetDeviceFormat(&self, id: PCWSTR, default: i32, format: *mut *mut c_void) -> HRESULT;
    fn ResetDeviceFormat(&self, id: PCWSTR) -> HRESULT;
    fn SetDeviceFormat(&self, id: PCWSTR, endpoint: *mut c_void, mix: *mut c_void) -> HRESULT;
    fn GetProcessingPeriod(&self, id: PCWSTR, default: i32, period: *mut i64, min: *mut i64) -> HRESULT;
    fn SetProcessingPeriod(&self, id: PCWSTR, period: *mut i64) -> HRESULT;
    fn GetShareMode(&self, id: PCWSTR, mode: *mut c_void) -> HRESULT;
    fn SetShareMode(&self, id: PCWSTR, mode: *mut c_void) -> HRESULT;
    fn GetPropertyValue(&self, id: PCWSTR, key: *const c_void, value: *mut c_void) -> HRESULT;
    fn SetPropertyValue(&self, id: PCWSTR, key: *const c_void, value: *mut c_void) -> HRESULT;
    fn SetDefaultEndpoint(&self, id: PCWSTR, role: ERole) -> HRESULT;
    fn SetEndpointVisibility(&self, id: PCWSTR, visible: i32) -> HRESULT;
}

const POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

/// Makes `id` the device in use, for everything (apps, calls and system sounds).
pub fn choose(id: &str) {
    use crate::diagnostics::{self, Operation, Outcome};
    unsafe {
        let p = match CoCreateInstance::<_, IPolicyConfig>(&POLICY_CONFIG, None, CLSCTX_ALL) {
            Ok(p) => p,
            Err(error) => {
                diagnostics::record_operation(Operation::AudioDevice, Outcome::WindowsError(error.code().0 as u32));
                return;
            }
        };
        let id = HSTRING::from(id);
        let mut result = Outcome::Succeeded;
        for role in [eConsole, eMultimedia, eCommunications] {
            let status = p.SetDefaultEndpoint(PCWSTR(id.as_ptr()), role);
            if status.is_err() {
                result = Outcome::WindowsError(status.0 as u32);
            }
        }
        diagnostics::record_operation(Operation::AudioDevice, result);
    }
    crate::status::devices_changed();
}

fn mic_volume() -> Option<IAudioEndpointVolume> {
    let e = enumerator()?;
    unsafe { e.GetDefaultAudioEndpoint(eCapture, eConsole).and_then(|d| d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)).ok() }
}

/// The microphone's level 0..1 and whether it's muted; None without a microphone.
pub fn mic() -> Option<(f32, bool)> {
    let v = mic_volume()?;
    unsafe { Some((v.GetMasterVolumeLevelScalar().ok()?, v.GetMute().ok()?.as_bool())) }
}

/// Sets the microphone's level (0..1). It stays muted if it was: only its button unmutes it
/// (a microphone turning on by itself would be a surprise).
pub fn set_mic(level: f32) {
    use crate::diagnostics::{self, Operation, Outcome};
    let outcome = mic_volume().map_or(Outcome::Unavailable, |v| unsafe {
        Outcome::windows_result(v.SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), std::ptr::null()))
    });
    diagnostics::record_operation(Operation::Microphone, outcome);
}

pub fn set_mic_mute(muted: bool) {
    use crate::diagnostics::{self, Operation, Outcome};
    let outcome = mic_volume().map_or(Outcome::Unavailable, |v| unsafe {
        Outcome::windows_result(v.SetMute(muted, std::ptr::null()))
    });
    diagnostics::record_operation(Operation::Microphone, outcome);
}
