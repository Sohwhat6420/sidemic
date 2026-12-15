//! Thin WASAPI helpers: find an endpoint by name, play into one, record from one, and list which processes have
//! an active audio session on one (how we see that Discord or a game has opened the microphone).

use windows::core::{Interface, Result, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, E_FAIL, S_OK};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::*;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};

pub const RATE: u32 = 48_000;

/// Every thread that touches audio calls this once (multithreaded apartment).
pub fn com_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

pub fn friendly_name(d: &IMMDevice) -> Result<String> {
    unsafe {
        let store = d.OpenPropertyStore(STGM_READ)?;
        Ok(store.GetValue(&PKEY_Device_FriendlyName)?.to_string())
    }
}

/// The first active endpoint whose name passes `pred`.
pub fn find(flow: EDataFlow, pred: impl Fn(&str) -> bool) -> Result<(IMMDevice, String)> {
    unsafe {
        let col = enumerator()?.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
        for i in 0..col.GetCount()? {
            let d = col.Item(i)?;
            let name = friendly_name(&d)?;
            if pred(&name) {
                return Ok((d, name));
            }
        }
    }
    Err(E_FAIL.into())
}

/// Windows' default endpoint for `flow` (the one Sound settings calls the default device) when its name passes
/// `pred`, otherwise the first active one that does. Without this the laptop-mic fallback took whichever capture
/// device Windows listed first, which can be a virtual mic or Stereo Mix rather than the user's own microphone.
pub fn find_default_first(flow: EDataFlow, pred: impl Fn(&str) -> bool) -> Result<(IMMDevice, String)> {
    unsafe {
        if let Ok(d) = enumerator()?.GetDefaultAudioEndpoint(flow, eConsole) {
            if let Ok(name) = friendly_name(&d) {
                if pred(&name) {
                    return Ok((d, name));
                }
            }
        }
    }
    find(flow, pred)
}

pub fn default_render() -> Result<(IMMDevice, String)> {
    unsafe {
        let d = enumerator()?.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let n = friendly_name(&d)?;
        Ok((d, n))
    }
}

/// Windows' default recording (capture) device for console and communications roles.
/// Returns `(device_id, friendly_name)` of the first role that isn't `CABLE Output`, or the
/// console device if both are `CABLE Output`.
pub fn default_capture() -> Result<(String, String)> {
    unsafe {
        let enumr = enumerator()?;
        let console = enumr.GetDefaultAudioEndpoint(eCapture, eConsole)?;
        let console_id = console.GetId()?.to_string()?;
        let console_name = friendly_name(&console)?;
        if !is_cable_output(&console_name) {
            return Ok((console_id, console_name));
        }
        if let Ok(comms) = enumr.GetDefaultAudioEndpoint(eCapture, eCommunications) {
            let comms_id = comms.GetId()?.to_string()?;
            let comms_name = friendly_name(&comms)?;
            if !is_cable_output(&comms_name) {
                return Ok((comms_id, comms_name));
            }
        }
        Ok((console_id, console_name))
    }
}

/// Whether `name` is VB-CABLE's virtual microphone output that apps should listen to.
pub fn is_cable_output(name: &str) -> bool {
    name.contains("CABLE Output")
}

/// Sets VB-CABLE's "CABLE Output" as Windows' default recording device (for console, multimedia and
/// communications roles) using `IPolicyConfig`. Returns the friendly name on success.
pub fn set_default_capture_cable() -> std::result::Result<String, String> {
    let (dev, name) = find(eCapture, is_cable_output).map_err(|e| format!("CABLE Output not found ({e})"))?;
    let id = unsafe { dev.GetId().and_then(|p| p.to_string().map_err(Into::into)) }.map_err(|e| e.to_string())?;
    set_default_endpoint(&id).map_err(|e| format!("Couldn't set default mic ({e})"))?;
    Ok(name)
}

#[allow(non_snake_case)]
fn set_default_endpoint(device_id: &str) -> Result<()> {
    use windows::core::{GUID, HRESULT, PCWSTR};
    // PolicyConfigClient (CLSID {870af99c-171d-4f9e-af0d-e63df40c2bc9})
    // IPolicyConfig (IID {f8679f50-850a-41cf-9c72-430f290290c8})
    const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
    const IID_IPOLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);

    #[repr(C)]
    struct IPolicyConfigVtbl {
        // IUnknown
        query_interface: unsafe extern "system" fn(*mut std::ffi::c_void, *const GUID, *mut *mut std::ffi::c_void) -> HRESULT,
        add_ref: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
        release: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
        // IPolicyConfig (methods 3..12 skipped)
        _pad: [usize; 10],
        // method 13: SetDefaultEndpoint(PCWSTR wszDeviceId, ERole eRole)
        set_default_endpoint: unsafe extern "system" fn(*mut std::ffi::c_void, PCWSTR, ERole) -> HRESULT,
    }

    #[repr(C)]
    struct IPolicyConfigRaw {
        vtbl: *const IPolicyConfigVtbl,
    }

    let wide: Vec<u16> = device_id.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let unk: windows::core::IUnknown = CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL)?;
        let mut raw: *mut std::ffi::c_void = std::ptr::null_mut();
        unk.query(&IID_IPOLICY_CONFIG, &mut raw).ok()?;
        let ptr = raw as *mut IPolicyConfigRaw;
        let res = (|| -> Result<()> {
            for role in [eConsole, eMultimedia, eCommunications] {
                ((*(*ptr).vtbl).set_default_endpoint)(ptr.cast(), PCWSTR(wide.as_ptr()), role).ok()?;
            }
            Ok(())
        })();
        ((*(*ptr).vtbl).release)(ptr.cast());
        res
    }
}

fn float_format(channels: u16) -> WAVEFORMATEXTENSIBLE {
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: channels,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 4 * channels as u32,
            nBlockAlign: 4 * channels,
            wBitsPerSample: 32,
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
        dwChannelMask: if channels == 2 { 3 } else { 4 },
        SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    }
}

/// The performance counter in 100 ns units: the clock WASAPI stamps captured packets with.
pub fn qpc_100ns() -> u64 {
    let (mut c, mut f) = (0i64, 1i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    (c as i128 * 10_000_000 / f.max(1) as i128) as u64
}

fn open_client(d: &IMMDevice, buffer_ms: i64) -> Result<IAudioClient> {
    open_client_flags(d, buffer_ms, 0)
}

fn open_client_flags(d: &IMMDevice, buffer_ms: i64, extra: u32) -> Result<IAudioClient> {
    unsafe {
        let client: IAudioClient = d.Activate(CLSCTX_ALL, None)?;
        // Windows converts our 48 kHz float stereo to whatever the device runs at.
        let fmt = float_format(2);
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY | extra,
            buffer_ms * 10_000,
            0,
            &fmt as *const _ as *const WAVEFORMATEX,
            None,
        )?;
        Ok(client)
    }
}

/// Plays mono 48 kHz float into an endpoint (both channels).
pub struct Render {
    client: IAudioClient,
    render: IAudioRenderClient,
    frames: u32,
}

impl Render {
    pub fn open(d: &IMMDevice) -> Result<Render> {
        unsafe {
            let client = open_client(d, 40)?;
            let render: IAudioRenderClient = client.GetService()?;
            let frames = client.GetBufferSize()?;
            client.Start()?;
            Ok(Render { client, render, frames })
        }
    }

    /// Frames queued in the device buffer that haven't played yet.
    pub fn queued(&self) -> u32 {
        unsafe { self.client.GetCurrentPadding().unwrap_or(self.frames) }
    }

    pub fn free(&self) -> u32 {
        self.frames.saturating_sub(self.queued())
    }

    /// False once Windows has pulled the device away (unplugged, driver restarted, resumed from sleep): every call
    /// then fails, and `queued` would read as a full buffer for ever.
    pub fn healthy(&self) -> bool {
        unsafe { self.client.GetCurrentPadding().is_ok() }
    }

    pub fn write(&self, mono: &[f32]) -> Result<()> {
        let n = mono.len().min(self.free() as usize);
        if n == 0 {
            return Ok(());
        }
        unsafe {
            let p = self.render.GetBuffer(n as u32)? as *mut f32;
            let out = std::slice::from_raw_parts_mut(p, n * 2);
            for (i, s) in mono[..n].iter().enumerate() {
                out[2 * i] = *s;
                out[2 * i + 1] = *s;
            }
            self.render.ReleaseBuffer(n as u32, 0)
        }
    }
}

impl Drop for Render {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// Records an endpoint as mono 48 kHz float.
pub struct Capture {
    client: IAudioClient,
    capture: IAudioCaptureClient,
}

impl Capture {
    pub fn open(d: &IMMDevice) -> Result<Capture> {
        unsafe {
            let client = open_client(d, 40)?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(Capture { client, capture })
        }
    }

    /// Records what a speaker is playing (WASAPI loopback). Windows sends nothing at all while nothing plays.
    pub fn open_loopback(d: &IMMDevice) -> Result<Capture> {
        unsafe {
            let client = open_client_flags(d, 40, AUDCLNT_STREAMFLAGS_LOOPBACK)?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(Capture { client, capture })
        }
    }

    /// Like `read`, but one call per packet with the time its first sample was captured (`qpc_100ns` clock).
    pub fn read_timed(&self, mut each: impl FnMut(u64, &[f32])) -> Result<()> {
        let mut mono = Vec::new();
        unsafe {
            loop {
                if self.capture.GetNextPacketSize()? == 0 {
                    return Ok(());
                }
                let mut data = std::ptr::null_mut();
                let (mut frames, mut flags, mut qpc) = (0u32, 0u32, 0u64);
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))?;
                mono.clear();
                if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null() {
                    mono.resize(frames as usize, 0.0);
                } else {
                    let s = std::slice::from_raw_parts(data as *const f32, frames as usize * 2);
                    mono.extend(s.chunks_exact(2).map(|c| 0.5 * (c[0] + c[1])));
                }
                self.capture.ReleaseBuffer(frames)?;
                each(qpc, &mono);
            }
        }
    }

    /// Appends whatever has arrived since the last call.
    pub fn read(&self, out: &mut Vec<f32>) -> Result<()> {
        unsafe {
            loop {
                if self.capture.GetNextPacketSize()? == 0 {
                    return Ok(());
                }
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null() {
                    out.extend(std::iter::repeat(0.0).take(frames as usize));
                } else {
                    let s = std::slice::from_raw_parts(data as *const f32, frames as usize * 2);
                    out.extend(s.chunks_exact(2).map(|c| 0.5 * (c[0] + c[1])));
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// The watcher's view of the two endpoints it polls 4 times a second: CABLE Output (who is listening) and the
/// default speaker (who is making sound). Looking the devices up each time cost ~1–2.5 ms per tick, so their
/// session managers are kept and only looked up again every few seconds (the default speaker can change) or
/// after an error.
#[derive(Default)]
pub struct Watch {
    cable: Option<IAudioSessionManager2>,
    speaker: Option<IAudioSessionManager2>,
    looked_up: Option<std::time::Instant>,
}

impl Watch {
    const RELOOK: std::time::Duration = std::time::Duration::from_secs(5);

    fn refresh(&mut self) {
        if self.looked_up.is_some_and(|t| t.elapsed() < Self::RELOOK) {
            return;
        }
        let mgr = |d: IMMDevice| -> Result<IAudioSessionManager2> { unsafe { d.Activate(CLSCTX_ALL, None) } };
        self.cable = find(eCapture, |n| n.contains("CABLE Output")).and_then(|(d, _)| mgr(d)).ok();
        self.speaker = default_render().and_then(|(d, _)| mgr(d)).ok();
        self.looked_up = Some(std::time::Instant::now());
    }

    /// Process ids that have CABLE Output open right now.
    pub fn mic_users(&mut self) -> Vec<u32> {
        self.refresh();
        let r = self.cable.as_ref().map(active_in);
        self.settle(r)
    }

    /// Process ids making sound on the default speaker right now.
    pub fn sounding(&mut self) -> Vec<u32> {
        self.refresh();
        let r = self.speaker.as_ref().map(sounding_in);
        self.settle(r)
    }

    fn settle(&mut self, r: Option<Result<Vec<u32>>>) -> Vec<u32> {
        match r {
            Some(Ok(p)) => p,
            // A device that went away fails here: look everything up again next time.
            Some(Err(_)) => {
                self.looked_up = None;
                Vec::new()
            }
            None => Vec::new(),
        }
    }
}

/// Process ids with an *active* audio session on this endpoint (a capture endpoint: who is listening;
/// a render endpoint: who is making sound).
pub fn active_sessions(d: &IMMDevice) -> Result<Vec<u32>> {
    active_in(&unsafe { d.Activate(CLSCTX_ALL, None) }?)
}

fn active_in(mgr: &IAudioSessionManager2) -> Result<Vec<u32>> {
    let mut pids = Vec::new();
    unsafe {
        let list = mgr.GetSessionEnumerator()?;
        for i in 0..list.GetCount()? {
            let s = list.GetSession(i)?;
            if s.GetState()? == AudioSessionStateActive {
                let s2: IAudioSessionControl2 = s.cast()?;
                // IsSystemSoundsSession is S_OK for the system sounds session (no real process); skip that one.
                if s2.IsSystemSoundsSession() != S_OK {
                    pids.push(s2.GetProcessId().unwrap_or(0));
                }
            }
        }
    }
    Ok(pids)
}

/// Process ids whose session on this render endpoint is actually making sound right now (peak above about
/// -50 dBFS). Plenty of apps keep a silent stream open all day, so "active" alone would duck the phone for ever.
pub fn sounding_sessions(d: &IMMDevice) -> Result<Vec<u32>> {
    sounding_in(&unsafe { d.Activate(CLSCTX_ALL, None) }?)
}

fn sounding_in(mgr: &IAudioSessionManager2) -> Result<Vec<u32>> {
    let mut pids = Vec::new();
    unsafe {
        let list = mgr.GetSessionEnumerator()?;
        for i in 0..list.GetCount()? {
            let s = list.GetSession(i)?;
            if s.GetState()? != AudioSessionStateActive {
                continue;
            }
            let s2: IAudioSessionControl2 = s.cast()?;
            if s2.IsSystemSoundsSession() == S_OK {
                continue;
            }
            let Ok(meter) = s.cast::<windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation>() else { continue };
            if meter.GetPeakValue().unwrap_or(0.0) > 0.003 {
                pids.push(s2.GetProcessId().unwrap_or(0));
            }
        }
    }
    Ok(pids)
}

/// Every active session on this endpoint as "name pid peak", for the TPL_DEBUG log.
pub fn session_debug(d: &IMMDevice) -> Result<Vec<String>> {
    let mut rows = Vec::new();
    unsafe {
        let mgr: IAudioSessionManager2 = d.Activate(CLSCTX_ALL, None)?;
        let list = mgr.GetSessionEnumerator()?;
        for i in 0..list.GetCount()? {
            let s = list.GetSession(i)?;
            if s.GetState()? != AudioSessionStateActive {
                continue;
            }
            let s2: IAudioSessionControl2 = s.cast()?;
            let pid = s2.GetProcessId().unwrap_or(0);
            let peak = s
                .cast::<windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation>()
                .and_then(|m| m.GetPeakValue())
                .unwrap_or(-1.0);
            let sys = s2.IsSystemSoundsSession() == S_OK;
            rows.push(format!("{}#{pid} peak={peak:.4}{}", process_name(pid).unwrap_or_default(), if sys { " (system)" } else { "" }));
        }
    }
    Ok(rows)
}

/// "Discord.exe" for a process id, or None if it's gone or protected.
pub fn process_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().map(str::to_owned)
    }
}
