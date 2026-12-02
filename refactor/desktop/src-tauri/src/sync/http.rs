//! HTTP/1.1 for fixture servers and Windows WinHTTP for production HTTPS.

use crate::error::{Result, SyncError};
use crate::json::Value;
use crate::protocol;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{IpAddr, TcpStream};
use std::time::Duration;

#[cfg(windows)]
#[path = "winhttp.rs"]
mod winhttp;

#[derive(Clone, Debug)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub prefix: String,
    pub secure: bool,
}

impl Endpoint {
    pub fn parse(server_url: &str) -> Result<Endpoint> {
        let trimmed = server_url.trim().trim_end_matches('/');
        let (rest, secure, default_port) = if let Some(rest) = trimmed.strip_prefix("http://") {
            (rest, false, 80)
        } else if let Some(rest) = trimmed.strip_prefix("https://") {
            (rest, true, 443)
        } else {
            return Err(SyncError::Config("服务地址必须以 HTTP 或 HTTPS 开头".to_string()));
        };
        let (authority, prefix) = match rest.find('/') {
            Some(index) => (&rest[..index], rest[index..].to_string()),
            None => (rest, String::new()),
        };
        if authority.is_empty() || authority.contains('@') || rest.contains(['?', '#', '\\'])
            || rest.chars().any(char::is_control) {
            return Err(SyncError::Config("服务地址的主机或 URL 格式无效".to_string()));
        }
        let (host, port) = if authority.starts_with('[') {
            let close = authority
                .find(']')
                .ok_or_else(|| SyncError::Config("IPv6 地址缺少 ]".to_string()))?;
            let host = authority[1..close].to_string();
            let port = if authority.len() > close + 1 {
                authority[close + 1..]
                    .strip_prefix(':')
                    .ok_or_else(|| SyncError::Config("IPv6 端口格式错误".to_string()))?
                    .parse::<u16>()
                    .map_err(|_| SyncError::Config("端口不是整数".to_string()))?
            } else {
                default_port
            };
            (host, port)
        } else if let Some((host, port)) = authority.rsplit_once(':') {
            if port.chars().all(|c| c.is_ascii_digit()) {
                (
                    host.to_string(),
                    port.parse::<u16>()
                        .map_err(|_| SyncError::Config("端口越界".to_string()))?,
                )
            } else {
                return Err(SyncError::Config("服务地址的端口无效".to_string()));
            }
        } else {
            (authority.to_string(), default_port)
        };
        if host.is_empty() {
            return Err(SyncError::Config("服务地址缺少主机".to_string()));
        }
        Ok(Endpoint { host, port, prefix, secure })
    }
}

#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn json(&self) -> Result<Value> {
        let text = String::from_utf8(self.body.clone())
            .map_err(|e| SyncError::Http(format!("响应不是 UTF-8: {e}")))?;
        Value::parse(&text).map_err(SyncError::Json)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

pub struct HttpClient {
    endpoint: Endpoint,
    token: String,
}

impl HttpClient {
    pub fn new(server_url: &str, token: &str) -> Result<HttpClient> {
        if token.chars().any(char::is_control) {
            return Err(SyncError::Config("设备令牌含控制字符".to_string()));
        }
        let endpoint = Endpoint::parse(server_url)?;
        let loopback = endpoint.host.eq_ignore_ascii_case("localhost")
            || endpoint.host.parse::<IpAddr>().is_ok_and(|address| address.is_loopback());
        if !endpoint.secure && !loopback {
            return Err(SyncError::Config("远程同步服务必须使用 HTTPS".to_string()));
        }
        Ok(HttpClient {
            endpoint,
            token: token.to_string(),
        })
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub fn get_json(&self, path: &str) -> Result<Value> {
        let response = self.request("GET", path, None, &[])?;
        if response.is_success() {
            response.json()
        } else {
            Err(non_success(&response))
        }
    }

    pub fn get_bytes(&self, path: &str) -> Result<Vec<u8>> {
        let response = self.request("GET", path, None, &[])?;
        if response.is_success() {
            Ok(response.body)
        } else {
            Err(non_success(&response))
        }
    }

    pub fn put_bytes(&self, path: &str, bytes: &[u8]) -> Result<Value> {
        let response = self.request("PUT", path, Some("application/octet-stream"), bytes)?;
        if response.is_success() {
            response.json()
        } else {
            Err(non_success(&response))
        }
    }

    pub fn post_json(&self, path: &str, body: &Value) -> Result<Value> {
        let text = body.serialize();
        let response = self.request("POST", path, Some("application/json"), text.as_bytes())?;
        if response.is_success() {
            response.json()
        } else {
            Err(non_success(&response))
        }
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: &[u8],
    ) -> Result<HttpResponse> {
        let mut last_error = None;
        for attempt in 0..3 {
            match self.request_once(method, path, content_type, body) {
                Ok(response) => return Ok(response),
                Err(error) if attempt < 2 && is_transport_error(&error) => {
                    last_error = Some(error);
                    std::thread::sleep(Duration::from_millis(30 * (attempt as u64 + 1)));
                }
                Err(error) => return Err(error),
            }
        }
        Err(last_error
            .unwrap_or_else(|| SyncError::Http("请求重试失败".to_string())))
    }

    fn request_once(
        &self,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: &[u8],
    ) -> Result<HttpResponse> {
        if self.endpoint.secure {
            #[cfg(windows)]
            return winhttp::request(&self.endpoint, &self.token, method, path, content_type, body);
            #[cfg(not(windows))]
            return Err(SyncError::NotSupported("HTTPS 同步需要 Windows".to_string()));
        }
        let mut stream = TcpStream::connect((self.endpoint.host.as_str(), self.endpoint.port))
            .map_err(|error| {
                SyncError::Http(format!(
                    "连接 {}:{} 失败: {error}",
                    self.endpoint.host, self.endpoint.port
                ))
            })?;
        if !stream.peer_addr()?.ip().is_loopback() {
            return Err(SyncError::Config("HTTP 同步只允许连接本机回环地址".to_string()));
        }
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        stream.set_write_timeout(Some(Duration::from_secs(30)))?;
        let full_path = format!("{}{}", self.endpoint.prefix, path);
        let mut head = format!(
            "{method} {full_path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nAccept: application/json\r\nConnection: close\r\n",
            self.endpoint.host, self.token
        );
        if let Some(content_type) = content_type {
            head.push_str(&format!("Content-Type: {content_type}\r\n"));
        }
        head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
        stream.write_all(head.as_bytes())?;
        if !body.is_empty() {
            stream.write_all(body)?;
        }
        stream.flush()?;

        let mut raw = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            match stream.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => raw.extend_from_slice(&buffer[..read]),
                Err(error)
                    if !raw.is_empty()
                        && matches!(
                            error.kind(),
                            std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::ConnectionAborted
                        ) =>
                {
                    // Windows 上服务端关闭连接时可能先返回 10054；只要已收到的
                    // 字节能解析成完整响应，就按成功处理，并让解析层校验长度。
                    break;
                }
                Err(error) => return Err(error.into()),
            }
        }
        parse_response(&raw)
    }
}

fn is_transport_error(error: &SyncError) -> bool {
    matches!(error, SyncError::Io(_) | SyncError::Http(_))
}

fn non_success(response: &HttpResponse) -> SyncError {
    match response.json() {
        Ok(value) => protocol::server_error(response.status, &value),
        Err(_) => SyncError::Http(format!(
            "HTTP {}: {}",
            response.status,
            response.text().chars().take(400).collect::<String>()
        )),
    }
}

fn parse_response(raw: &[u8]) -> Result<HttpResponse> {
    let header_end = find_subslice(raw, b"\r\n\r\n")
        .ok_or_else(|| SyncError::Http("响应缺少 HTTP 头结束标记".to_string()))?;
    let header_text = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = header_text.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| SyncError::Http("响应缺少状态行".to_string()))?;
    let mut status_parts = status_line.split_whitespace();
    let _version = status_parts.next();
    let status = status_parts
        .next()
        .ok_or_else(|| SyncError::Http("响应缺少状态码".to_string()))?
        .parse::<u16>()
        .map_err(|_| SyncError::Http(format!("无效状态行: {status_line}")))?;
    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let mut body = raw[header_end + 4..].to_vec();
    let chunked = headers
        .get("transfer-encoding")
        .map(|value| value.to_ascii_lowercase().contains("chunked"))
        .unwrap_or(false);
    if chunked {
        body = decode_chunked(&body)?;
    } else if let Some(length) = headers.get("content-length") {
        if let Ok(length) = length.parse::<usize>() {
            if body.len() < length {
                return Err(SyncError::Http(format!(
                    "响应正文不完整：声明 {length} 字节，实际 {} 字节",
                    body.len()
                )));
            }
            if body.len() > length {
                body.truncate(length);
            }
        }
    }
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

fn decode_chunked(input: &[u8]) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut position = 0;
    loop {
        let line_end = find_subslice(&input[position..], b"\r\n")
            .ok_or_else(|| SyncError::Http("chunk 长度行不完整".to_string()))?
            + position;
        let line = String::from_utf8_lossy(&input[position..line_end]);
        let size_text = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| SyncError::Http(format!("无效 chunk 长度: {size_text}")))?;
        position = line_end + 2;
        if size == 0 {
            return Ok(output);
        }
        if position + size + 2 > input.len() {
            return Err(SyncError::Http("chunk 数据不完整".to_string()));
        }
        output.extend_from_slice(&input[position..position + size]);
        position += size;
        if &input[position..position + 2] != b"\r\n" {
            return Err(SyncError::Http("chunk 结尾缺少 CRLF".to_string()));
        }
        position += 2;
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

pub fn encode_segment(value: &str) -> String {
    let mut output = String::new();
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                output.push(*byte as char)
            }
            other => output.push_str(&format!("%{other:02X}")),
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_endpoint() {
        let endpoint = Endpoint::parse("http://127.0.0.1:8080/api").unwrap();
        assert_eq!(endpoint.host, "127.0.0.1");
        assert_eq!(endpoint.port, 8080);
        assert_eq!(endpoint.prefix, "/api");
        let https = Endpoint::parse("https://x").unwrap();
        assert!(https.secure);
        assert_eq!(https.port, 443);
        assert!(Endpoint::parse("https://user@example.invalid").is_err());
        let endpoint = Endpoint::parse("http://localhost").unwrap();
        assert_eq!(endpoint.port, 80);
    }

    #[test]
    fn restricts_cleartext_to_loopback() {
        for url in ["http://localhost:9000", "http://127.0.0.1", "http://[::1]"] {
            assert!(HttpClient::new(url, "fixture-token").is_ok(), "{url}");
        }
        assert!(HttpClient::new("http://192.0.2.1", "fixture-token").is_err());
        assert!(HttpClient::new("http://example.invalid", "fixture-token").is_err());
        assert!(HttpClient::new("https://example.invalid", "fixture-token").is_ok());
    }

    #[test]
    fn decodes_chunked_body() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n3\r\n:1}\r\n0\r\n\r\n";
        let response = parse_response(raw).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.text(), "{\"a\":1}");
    }

    #[test]
    fn encodes_segments() {
        assert_eq!(encode_segment("workspace_W"), "workspace_W");
        assert_eq!(encode_segment("a b/c"), "a%20b%2Fc");
    }
}
