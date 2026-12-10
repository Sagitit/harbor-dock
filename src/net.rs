//! HTTPS requests through WinHTTP.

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
    request(url, max, accept, None)
}

pub fn post_support_log(url: &str, report: &str) -> std::result::Result<(), String> {
    if report.len() > 24 * 1024 {
        return Err("support log is too big".into());
    }
    request(url, 0, "", Some(report.as_bytes())).map(|_| ())
}

fn request(url: &str, max: usize, accept: &str, body: Option<&[u8]>) -> std::result::Result<Vec<u8>, String> {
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
        let loopback = matches!(host_s.as_str(), "localhost" | "127.0.0.1");
        let local = loopback && if body.is_some() { cfg!(test) } else { cfg!(feature = "update-test") };
        if !secure && !local {
            return Err("not a secure address".into());
        }
        let session = Handle(WinHttpOpen(w!("HarborDock"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if session.0.is_null() {
            return Err(offline());
        }
        if body.is_some() {
            WinHttpSetTimeouts(session.0, 5_000, 5_000, 5_000, 15_000).map_err(|_| offline())?;
        } else {
            let _ = WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 60_000);
        }
        let host_w = HSTRING::from(host_s.as_str());
        let connect = Handle(WinHttpConnect(session.0, &host_w, uc.nPort, 0));
        if connect.0.is_null() {
            return Err(offline());
        }
        let path_w = HSTRING::from(String::from_utf16_lossy(&path[..uc.dwUrlPathLength as usize]).as_str());
        let flags = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let method = if body.is_some() { w!("POST") } else { w!("GET") };
        let request = Handle(WinHttpOpenRequest(connect.0, method, &path_w, PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags));
        if request.0.is_null() {
            return Err(offline());
        }
        let expected_code = if let Some(body) = body {
            let policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes();
            WinHttpSetOption(Some(request.0), WINHTTP_OPTION_REDIRECT_POLICY, Some(&policy)).map_err(|_| offline())?;
            let headers: Vec<u16> = "Content-Type: text/plain; charset=utf-8\r\n".encode_utf16().collect();
            let size = body.len() as u32;
            WinHttpSendRequest(request.0, Some(&headers), Some(body.as_ptr().cast()), size, size, 0).map_err(|_| offline())?;
            201
        } else {
            let headers: Vec<u16> = format!("Accept: {accept}\r\n").encode_utf16().collect();
            WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0).map_err(|_| offline())?;
            200
        };
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|_| offline())?;
        let mut code = 0u32;
        let mut len = 4u32;
        let _ = WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut code as *mut u32 as *mut _), &mut len, std::ptr::null_mut());
        if code != expected_code {
            return Err(format!("the server answered {code}"));
        }
        if body.is_some() {
            return Ok(Vec::new());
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::time::Duration;

    #[test]
    fn support_log_posts_utf8_and_requires_created_without_following_redirects() {
        let report = "Test brightness event – Windows";
        for response in [
            "HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:1/elsewhere\r\nContent-Length: 0\r\n\r\n",
        ] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let url = format!("http://{}/v1/reports", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut incoming = BufReader::new(&mut socket);
                let mut first = String::new();
                incoming.read_line(&mut first).unwrap();
                assert_eq!(first, "POST /v1/reports HTTP/1.1\r\n");
                let mut content_length = None;
                let mut correct_type = false;
                for line in incoming.by_ref().lines() {
                    let line = line.unwrap().to_ascii_lowercase();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(length) = line.strip_prefix("content-length: ") {
                        content_length = Some(length.parse::<usize>().unwrap());
                    }
                    correct_type |= line == "content-type: text/plain; charset=utf-8";
                }
                assert!(correct_type);
                assert_eq!(content_length, Some(report.len()));
                let mut body = vec![0; report.len()];
                incoming.read_exact(&mut body).unwrap();
                assert_eq!(body, report.as_bytes());
                socket.write_all(response.as_bytes()).unwrap();
            });
            let result = post_support_log(&url, report);
            if response.contains("201 Created") {
                assert_eq!(result, Ok(()));
            } else {
                assert_eq!(result, Err("the server answered 307".into()));
            }
            server.join().unwrap();
        }
    }
}
