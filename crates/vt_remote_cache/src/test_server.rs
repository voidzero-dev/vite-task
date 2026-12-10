//! A loopback HTTP server for tests, which serves one request at a time.

use std::{
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, TcpListener},
    sync::Arc,
    time::{Duration, SystemTime},
};

use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa, KeyPair,
    KeyUsagePurpose, SanType,
};

pub fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// Accept one HTTP request, respond with `status_line` and `body`, and
/// return the raw request. The response closes the connection, so the client
/// sends its next request on a new one.
pub fn serve_once(listener: &TcpListener, status_line: &str, body: &[u8]) -> Vec<u8> {
    serve_raw_once(listener, &response(status_line, body))
}

/// Accept one HTTP request, write `response`, close the connection, and
/// return the raw request.
pub fn serve_raw_once(listener: &TcpListener, response: &[u8]) -> Vec<u8> {
    let (mut stream, _) = listener.accept().unwrap();
    let request = read_request(&mut stream).expect("a request");
    stream.write_all(response).unwrap();
    request
}

/// Accept one connection, serve one HTTP request over TLS with `config`,
/// respond with `status_line` and an empty body, and return the raw request.
/// Returns `None` if the client closes the connection without sending a
/// request, as it does when it rejects the server's certificate.
pub fn serve_tls_once(
    listener: &TcpListener,
    config: Arc<rustls::ServerConfig>,
    status_line: &str,
) -> Option<Vec<u8>> {
    let (stream, _) = listener.accept().unwrap();
    let mut tls = rustls::StreamOwned::new(rustls::ServerConnection::new(config).unwrap(), stream);
    let request = read_request(&mut tls)?;
    tls.write_all(&response(status_line, b"")).unwrap();
    tls.conn.send_close_notify();
    // The client may close the connection once it has the response.
    let _ = tls.flush();
    Some(request)
}

/// A certificate authority for local HTTPS servers.
pub struct TestCa(CertifiedIssuer<'static, KeyPair>);

impl TestCa {
    pub fn new(common_name: &str) -> Self {
        let mut params = short_lived_params(common_name);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        Self(CertifiedIssuer::self_signed(params, key).unwrap())
    }

    /// The CA's own certificate, to trust as a root.
    pub fn certificate(&self) -> crate::Certificate {
        crate::Certificate::from_der(self.0.der()).unwrap()
    }

    /// The CA's own certificate as a PEM bundle, for `SSL_CERT_FILE`.
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    pub fn pem(&self) -> Vec<u8> {
        use base64::{Engine as _, engine::general_purpose::STANDARD};

        let mut pem = b"-----BEGIN CERTIFICATE-----\n".to_vec();
        for line in STANDARD.encode(self.0.der()).as_bytes().chunks(64) {
            pem.extend_from_slice(line);
            pem.push(b'\n');
        }
        pem.extend_from_slice(b"-----END CERTIFICATE-----\n");
        pem
    }

    /// A server configuration with a certificate for `127.0.0.1` that this
    /// CA signs.
    pub fn server_config(&self) -> Arc<rustls::ServerConfig> {
        let mut params = short_lived_params("127.0.0.1");
        params.subject_alt_names = vec![SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST))];
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let leaf = params.signed_by(&key, &self.0).unwrap();
        // The server names its own provider: the client installs the process
        // default on macOS and Linux, and uses SChannel on Windows.
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![leaf.der().clone()], key.into())
        .unwrap();
        Arc::new(config)
    }
}

/// Certificate parameters valid from yesterday to tomorrow. macOS rejects
/// server certificates that are valid for more than 825 days.
fn short_lived_params(common_name: &str) -> CertificateParams {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap();
    let day = Duration::from_hours(24);
    let epoch = rcgen::date_time_ymd(1970, 1, 1);
    let mut params = CertificateParams::default();
    params.not_before = epoch + now.saturating_sub(day);
    params.not_after = epoch + (now + day);
    params.distinguished_name.push(rcgen::DnType::CommonName, common_name);
    params
}

fn response(status_line: &str, body: &[u8]) -> Vec<u8> {
    let headers = vt_str::format!(
        "{status_line}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n",
        body.len()
    );
    [headers.as_bytes(), body].concat()
}

/// Read one HTTP request from `stream`. Returns `None` if the connection
/// closes or fails before the first byte.
fn read_request(stream: &mut impl Read) -> Option<Vec<u8>> {
    let mut request = Vec::new();
    let mut buf = [0; 4096];
    let header_end = loop {
        let n = match stream.read(&mut buf) {
            Ok(0) | Err(_) if request.is_empty() => return None,
            result => result.unwrap(),
        };
        assert_ne!(n, 0, "connection closed before the request headers ended");
        request.extend_from_slice(&buf[..n]);
        if let Some(pos) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let content_length: usize = std::str::from_utf8(&request[..header_end])
        .unwrap()
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse().unwrap())
        })
        .unwrap_or(0);
    while request.len() < header_end + content_length {
        let n = stream.read(&mut buf).unwrap();
        assert_ne!(n, 0, "connection closed before the request body ended");
        request.extend_from_slice(&buf[..n]);
    }
    Some(request)
}

/// Whether no connection is waiting on `listener`, so no request was sent to
/// it since the last one served.
pub fn no_request_waiting(listener: &TcpListener) -> bool {
    listener.set_nonblocking(true).unwrap();
    let waiting = listener.accept();
    listener.set_nonblocking(false).unwrap();
    waiting.is_err_and(|err| err.kind() == std::io::ErrorKind::WouldBlock)
}
