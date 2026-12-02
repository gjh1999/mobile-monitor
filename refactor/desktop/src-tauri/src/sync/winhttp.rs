use super::{Endpoint, HttpResponse};
use crate::error::{Result, SyncError};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::ptr::null;

type Internet = *mut c_void;
const NO_PROXY: u32 = 1;
const FLAG_SECURE: u32 = 0x0080_0000;
const OPTION_REDIRECT_POLICY: u32 = 88;
const REDIRECT_NEVER: u32 = 0;
const QUERY_STATUS_NUMBER: u32 = 19 | 0x2000_0000;

#[link(name = "winhttp")]
extern "system" {
    fn WinHttpOpen(agent: *const u16, access: u32, proxy: *const u16, bypass: *const u16, flags: u32) -> Internet;
    fn WinHttpConnect(session: Internet, host: *const u16, port: u16, reserved: u32) -> Internet;
    fn WinHttpOpenRequest(connection: Internet, method: *const u16, path: *const u16, version: *const u16,
        referer: *const u16, accepted: *const *const u16, flags: u32) -> Internet;
    fn WinHttpSetTimeouts(handle: Internet, resolve: i32, connect: i32, send: i32, receive: i32) -> i32;
    fn WinHttpSetOption(handle: Internet, option: u32, buffer: *const c_void, length: u32) -> i32;
    fn WinHttpSendRequest(handle: Internet, headers: *const u16, headers_len: u32, body: *const c_void,
        body_len: u32, total_len: u32, context: usize) -> i32;
    fn WinHttpReceiveResponse(handle: Internet, reserved: *const c_void) -> i32;
    fn WinHttpQueryHeaders(handle: Internet, level: u32, name: *const u16, buffer: *mut c_void,
        length: *mut u32, index: *mut u32) -> i32;
    fn WinHttpReadData(handle: Internet, buffer: *mut c_void, length: u32, read: *mut u32) -> i32;
    fn WinHttpCloseHandle(handle: Internet) -> i32;
}

struct Handle(Internet);

impl Handle {
    fn new(handle: Internet, operation: &str) -> Result<Self> {
        check(!handle.is_null(), operation)?;
        Ok(Self(handle))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn check(success: bool, operation: &str) -> Result<()> {
    if !success {
        return Err(SyncError::Http(format!("WinHTTP {operation}: {}", std::io::Error::last_os_error())));
    }
    Ok(())
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub(super) fn request(endpoint: &Endpoint, token: &str, method: &str, path: &str,
                      content_type: Option<&str>, body: &[u8]) -> Result<HttpResponse> {
    let body_len = u32::try_from(body.len())
        .map_err(|_| SyncError::Http("HTTPS 请求体超过 WinHTTP 限额".to_string()))?;
    let agent = wide("Lanxi Sync");
    let host = wide(&endpoint.host);
    let method = wide(method);
    let path = wide(&format!("{}{}", endpoint.prefix, path));
    let mut headers = format!("Authorization: Bearer {token}\r\nAccept: application/json\r\n");
    if let Some(content_type) = content_type {
        headers.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    let headers = wide(&headers);
    // The synchronous calls copy or consume the buffers while they remain alive.
    // Windows validates the server certificate using its normal trust store.
    unsafe {
        let session = Handle::new(WinHttpOpen(agent.as_ptr(), NO_PROXY, null(), null(), 0), "open")?;
        check(WinHttpSetTimeouts(session.0, 30_000, 30_000, 30_000, 30_000) != 0, "timeouts")?;
        let connection = Handle::new(WinHttpConnect(session.0, host.as_ptr(), endpoint.port, 0), "connect")?;
        let request = Handle::new(WinHttpOpenRequest(connection.0, method.as_ptr(), path.as_ptr(), null(),
            null(), null(), FLAG_SECURE), "open request")?;
        check(WinHttpSetOption(request.0, OPTION_REDIRECT_POLICY, (&REDIRECT_NEVER as *const u32).cast(), 4) != 0,
            "disable redirects")?;
        let data = if body.is_empty() { null() } else { body.as_ptr().cast() };
        check(WinHttpSendRequest(request.0, headers.as_ptr(), u32::MAX, data, body_len, body_len, 0) != 0, "send")?;
        check(WinHttpReceiveResponse(request.0, null()) != 0, "receive")?;
        let mut status = 0u32;
        let mut length = 4;
        check(WinHttpQueryHeaders(request.0, QUERY_STATUS_NUMBER, null(), (&mut status as *mut u32).cast(),
            &mut length, std::ptr::null_mut()) != 0, "read status")?;
        let mut response = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            let mut read = 0;
            check(WinHttpReadData(request.0, buffer.as_mut_ptr().cast(), buffer.len() as u32, &mut read) != 0,
                "read response")?;
            if read == 0 {
                break;
            }
            response.extend_from_slice(&buffer[..read as usize]);
        }
        Ok(HttpResponse { status: status as u16, headers: BTreeMap::new(), body: response })
    }
}
