//! Downloads over HTTPS (WinHTTP): the updater, the weather and stock prices.

use windows::Win32::Networking::WinHttp::*;
use windows::core::*;

struct Handle(*mut core::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// Downloads `url` (HTTPS; plain HTTP only from this PC, in test builds), at most `max` bytes.
pub fn get(url: &str, max: usize, accept: &str) -> std::result::Result<Vec<u8>, String> {
    let offline = || "no connection".to_string();
    let wurl: Vec<u16> = url.encode_utf16().collect();
    let mut host = vec![0u16; 256];
    let mut path = vec![0u16; 2048];
    let mut uc = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: PWSTR(host.as_mut_ptr()),
        dwHostNameLength: host.len() as u32,
        lpszUrlPath: PWSTR(path.as_mut_ptr()),
        dwUrlPathLength: path.len() as u32,
        ..Default::default()
    };
    unsafe {
        WinHttpCrackUrl(&wurl, 0, &mut uc).map_err(|_| "bad address".to_string())?;
        let host_s = String::from_utf16_lossy(&host[..uc.dwHostNameLength as usize]);
        let secure = uc.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS;
        let local = cfg!(feature = "update-test") && matches!(host_s.as_str(), "localhost" | "127.0.0.1");
        if !secure && !local {
            return Err("not a secure address".into());
        }
        let session = Handle(WinHttpOpen(w!("HarborDock"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if session.0.is_null() {
            return Err(offline());
        }
        let _ = WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 60_000);
        let host_w = HSTRING::from(host_s.as_str());
        let connect = Handle(WinHttpConnect(session.0, &host_w, uc.nPort, 0));
        if connect.0.is_null() {
            return Err(offline());
        }
        let path_w = HSTRING::from(String::from_utf16_lossy(&path[..uc.dwUrlPathLength as usize]).as_str());
        let flags = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let request = Handle(WinHttpOpenRequest(connect.0, w!("GET"), &path_w, PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags));
        if request.0.is_null() {
            return Err(offline());
        }
        let headers: Vec<u16> = format!("Accept: {accept}\r\n").encode_utf16().collect();
        WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0).map_err(|_| offline())?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|_| offline())?;
        let mut code = 0u32;
        let mut len = 4u32;
        let _ = WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut code as *mut u32 as *mut _), &mut len, std::ptr::null_mut());
        if code != 200 {
            return Err(format!("the server answered {code}"));
        }
        let mut out = Vec::new();
        loop {
            let mut avail = 0u32;
            WinHttpQueryDataAvailable(request.0, &mut avail).map_err(|_| "the download broke off".to_string())?;
            if avail == 0 {
                break;
            }
            let start = out.len();
            if start + avail as usize > max {
                return Err("the download is too big".into());
            }
            out.resize(start + avail as usize, 0);
            let mut read = 0u32;
            WinHttpReadData(request.0, out[start..].as_mut_ptr() as *mut _, avail, &mut read).map_err(|_| "the download broke off".to_string())?;
            out.truncate(start + read as usize);
        }
        Ok(out)
    }
}
