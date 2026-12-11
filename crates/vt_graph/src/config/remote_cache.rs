//! Global remote cache configuration resolved from `vite.config.*`.

use std::{collections::BTreeMap, fmt, sync::Arc};

use cow_utils::CowUtils as _;
use serde::{Deserialize, Serialize, Serializer};
use vt_str::Str;

use super::user::UserRemoteCacheConfig;

/// A credential. Debug output and serialized plans show a placeholder
/// instead of its value.
#[derive(Clone, PartialEq, Eq, Hash, Deserialize)]
#[serde(transparent)]
pub struct Secret(Arc<str>);

impl Secret {
    const REDACTED: &str = "<redacted>";

    #[must_use]
    pub const fn new(value: Arc<str>) -> Self {
        Self(value)
    }

    /// The value, for sending it where it's needed.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(Self::REDACTED)
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(Self::REDACTED)
    }
}

/// Environment variable prefix for overriding or setting individual remote
/// cache headers (`VP_REMOTE_CACHE_HEADER_<NAME>=<VALUE>`).
pub const HEADER_ENV_PREFIX: &str = "VP_REMOTE_CACHE_HEADER_";

/// Headers that control HTTP framing, routing, transport, or body encoding, or
/// that state the protocol version `vp` implements, and cannot be configured as
/// custom remote cache headers.
pub const BLOCKED_HEADER_NAMES: &[&str] = &[
    "host",
    "content-length",
    "content-type",
    "content-encoding",
    "accept-encoding",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "proxy-connection",
    "upgrade",
    "te",
    "trailer",
    "expect",
    "range",
    "proxy-authorization",
    "vp-remote-cache-protocol",
];

/// Maximum byte length of an HTTP header name accepted by the `http` crate
/// (`http::HeaderName::from_bytes` rejects names longer than `u16::MAX`).
const MAX_HEADER_NAME_LEN: usize = u16::MAX as usize;

/// A validated, canonical lowercase HTTP header name for remote cache requests.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct HeaderName(Str);

impl HeaderName {
    /// Canonical lowercase `authorization` header name.
    pub const AUTHORIZATION: &str = "authorization";

    /// Parse and normalize an HTTP header name.
    ///
    /// Rejects empty names, names longer than 65,535 bytes, characters outside
    /// RFC 9110 `tchar`, and the [`BLOCKED_HEADER_NAMES`].
    ///
    /// # Errors
    ///
    /// Returns [`InvalidHeaderNameError`] if the name is empty, too long, has
    /// invalid syntax, or is blocked.
    pub fn parse(raw: &str) -> Result<Self, InvalidHeaderNameError> {
        if raw.is_empty() {
            return Err(InvalidHeaderNameError::Empty);
        }
        if raw.len() > MAX_HEADER_NAME_LEN {
            return Err(InvalidHeaderNameError::TooLong);
        }
        if !raw.bytes().all(is_tchar) {
            return Err(InvalidHeaderNameError::InvalidSyntax);
        }
        let lower = raw.cow_to_ascii_lowercase();
        if BLOCKED_HEADER_NAMES.contains(&lower.as_ref()) {
            return Err(InvalidHeaderNameError::Blocked(Str::from(lower.as_ref())));
        }
        Ok(Self(Str::from(lower.as_ref())))
    }

    /// Parse a header name from the suffix of a `VP_REMOTE_CACHE_HEADER_<name>`
    /// environment variable, converting `_` to `-`.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidHeaderNameError`] if the suffix is empty, has invalid
    /// characters, or names a blocked header.
    pub fn from_env_suffix(suffix: &str) -> Result<Self, InvalidHeaderNameError> {
        let normalized = suffix.cow_replace('_', "-");
        Self::parse(normalized.as_ref())
    }

    /// Returns the canonical lowercase header name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// Returns `true` if this header is `authorization`.
    #[must_use]
    pub fn is_authorization(&self) -> bool {
        self.0.as_str() == Self::AUTHORIZATION
    }
}

impl fmt::Display for HeaderName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.as_str())
    }
}

/// RFC 9110 §5.6.2 `tchar`.
const fn is_tchar(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// Why a configured remote cache header name is invalid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidHeaderNameError {
    #[error("header name must not be empty")]
    Empty,
    #[error("header name exceeds maximum length of {MAX_HEADER_NAME_LEN} bytes")]
    TooLong,
    #[error("header name contains invalid HTTP token characters")]
    InvalidSyntax,
    #[error("header '{0}' is reserved and cannot be configured")]
    Blocked(Str),
}

/// Why a configured remote cache header value is invalid.
///
/// None of the variants store or display the header value, since it may be a
/// credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidHeaderValueError {
    #[error("header value must not contain line breaks (CR or LF)")]
    ContainsLineBreak,
    #[error("header value must not have leading or trailing whitespace")]
    LeadingOrTrailingWhitespace,
    #[error("header value contains invalid or non-ASCII characters")]
    InvalidCharacter,
}

/// Validate a remote cache HTTP header value and wrap it in a [`Secret`].
///
/// Allows empty values (valid per RFC 9110 §5.5), and rejects line breaks
/// (`\r`/`\n`), any byte other than printable ASCII (`0x21..=0x7E`), space
/// (`0x20`), or horizontal tab (`0x09`), and leading or trailing whitespace.
///
/// # Errors
///
/// Returns [`InvalidHeaderValueError`] without echoing the value.
pub fn validate_header_value(raw: &str) -> Result<Secret, InvalidHeaderValueError> {
    if raw.bytes().any(|b| matches!(b, b'\r' | b'\n')) {
        return Err(InvalidHeaderValueError::ContainsLineBreak);
    }
    if !raw.bytes().all(|b| matches!(b, 0x21..=0x7E | b' ' | b'\t')) {
        return Err(InvalidHeaderValueError::InvalidCharacter);
    }
    if raw.starts_with([' ', '\t']) || raw.ends_with([' ', '\t']) {
        return Err(InvalidHeaderValueError::LeadingOrTrailingWhitespace);
    }
    Ok(Secret::new(Arc::from(raw)))
}

/// Why a remote cache endpoint URL was rejected.
///
/// Messages never include the URL itself, since it may contain credentials.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidEndpointUrlError {
    #[error(transparent)]
    Parse(#[from] url::ParseError),
    #[error("URL scheme must be http or https")]
    UnsupportedScheme,
    #[error("URL must include a host")]
    MissingHost,
}

/// Validate a remote cache endpoint URL.
///
/// Requires a valid `http://` or `https://` URL with a host whose path can hold
/// route segments (`/fetch`, `/store`, `/blob/...`).
///
/// # Errors
///
/// Returns [`InvalidEndpointUrlError`] without echoing the URL.
pub fn validate_endpoint_url(raw: &str) -> Result<Arc<str>, InvalidEndpointUrlError> {
    let parsed = url::Url::parse(raw)?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(InvalidEndpointUrlError::UnsupportedScheme);
    }
    if parsed.cannot_be_a_base() || !parsed.has_host() {
        return Err(InvalidEndpointUrlError::MissingHost);
    }
    Ok(Arc::from(raw))
}

/// Resolved remote cache configuration from the workspace root's `cache.remote`.
#[derive(Debug, Clone, Default)]
pub struct ResolvedGlobalRemoteCacheConfig {
    /// Validated remote cache endpoint from `cache.remote.url`, if configured.
    /// Planning uses `VP_REMOTE_CACHE_URL` instead when it's set.
    pub url: Option<Arc<str>>,
    /// Custom HTTP headers from `cache.remote.headers`, sorted by canonical
    /// lowercase header name.
    pub headers: Arc<[(HeaderName, Secret)]>,
}

impl ResolvedGlobalRemoteCacheConfig {
    /// Resolve and validate `cache.remote` from user configuration.
    ///
    /// # Errors
    ///
    /// Returns [`ResolveGlobalCacheConfigError`] if the URL is invalid or any
    /// header name or value is invalid or duplicated.
    pub(crate) fn resolve_from(
        config: &UserRemoteCacheConfig,
    ) -> Result<Self, ResolveGlobalCacheConfigError> {
        let url = match config.url.as_deref() {
            None | Some("") => None,
            Some(raw) => Some(
                validate_endpoint_url(raw)
                    .map_err(|error| ResolveGlobalCacheConfigError::InvalidUrl { error })?,
            ),
        };

        let mut resolved_headers = BTreeMap::<HeaderName, (Str, Secret)>::new();

        if let Some(raw_headers) = &config.headers {
            let mut sorted_raw: Vec<(&Str, &Secret)> = raw_headers.iter().collect();
            sorted_raw.sort_by_key(|(a, _)| *a);

            for (raw_name, raw_value) in sorted_raw {
                let header = HeaderName::parse(raw_name.as_str()).map_err(|error| {
                    ResolveGlobalCacheConfigError::InvalidHeaderName {
                        name: raw_name.clone(),
                        error,
                    }
                })?;

                if let Some((first, _)) = resolved_headers.get(&header) {
                    return Err(ResolveGlobalCacheConfigError::DuplicateHeaderName {
                        header,
                        first: first.clone(),
                        second: raw_name.clone(),
                    });
                }

                let validated = validate_header_value(raw_value.expose()).map_err(|error| {
                    ResolveGlobalCacheConfigError::InvalidHeaderValue {
                        header: header.clone(),
                        error,
                    }
                })?;

                resolved_headers.insert(header, (raw_name.clone(), validated));
            }
        }

        let headers: Arc<[(HeaderName, Secret)]> =
            resolved_headers.into_iter().map(|(header, (_, value))| (header, value)).collect();

        Ok(Self { url, headers })
    }
}

/// Strip [`HEADER_ENV_PREFIX`] from `name` using ASCII case-insensitive
/// matching, returning the remaining header suffix if the prefix matches.
#[must_use]
pub fn strip_header_env_prefix_case_insensitive(name: &str) -> Option<&str> {
    if name.len() >= HEADER_ENV_PREFIX.len()
        && name.is_char_boundary(HEADER_ENV_PREFIX.len())
        && name[..HEADER_ENV_PREFIX.len()].eq_ignore_ascii_case(HEADER_ENV_PREFIX)
    {
        Some(&name[HEADER_ENV_PREFIX.len()..])
    } else {
        None
    }
}

/// Errors resolving the workspace root's global `cache` configuration.
#[derive(Debug, thiserror::Error)]
pub enum ResolveGlobalCacheConfigError {
    /// The URL isn't shown, since it may contain credentials.
    #[error("invalid remote cache URL in cache.remote.url")]
    InvalidUrl {
        #[source]
        error: InvalidEndpointUrlError,
    },
    #[error("invalid remote cache header name '{name}'")]
    InvalidHeaderName {
        name: Str,
        #[source]
        error: InvalidHeaderNameError,
    },
    #[error(
        "duplicate remote cache header '{header}': configured as both '{first}' and '{second}'"
    )]
    DuplicateHeaderName { header: HeaderName, first: Str, second: Str },
    /// The value isn't shown, since it can be a credential.
    #[error("invalid value for remote cache header '{header}'")]
    InvalidHeaderValue {
        header: HeaderName,
        #[source]
        error: InvalidHeaderValueError,
    },
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::config::user::{ResolvedGlobalCacheConfig, UserGlobalCacheConfig};

    fn resolve_remote(
        value: &serde_json::Value,
    ) -> Result<ResolvedGlobalRemoteCacheConfig, ResolveGlobalCacheConfigError> {
        let global: UserGlobalCacheConfig =
            serde_json::from_value(json!({ "remote": value })).unwrap();
        ResolvedGlobalCacheConfig::resolve_from(Some(&global)).map(|resolved| resolved.remote)
    }

    #[test]
    fn header_name_parses_and_normalizes_valid_tokens() {
        let name = HeaderName::parse("CF-Access-Client-Id").unwrap();
        assert_eq!(name.as_str(), "cf-access-client-id");
        assert!(!name.is_authorization());

        let auth = HeaderName::parse("Authorization").unwrap();
        assert_eq!(auth.as_str(), "authorization");
        assert!(auth.is_authorization());

        let env_name = HeaderName::from_env_suffix("CF_ACCESS_CLIENT_SECRET").unwrap();
        assert_eq!(env_name.as_str(), "cf-access-client-secret");
    }

    #[test]
    fn header_name_rejects_empty_invalid_and_blocked() {
        assert_eq!(HeaderName::parse(""), Err(InvalidHeaderNameError::Empty));
        assert_eq!(HeaderName::from_env_suffix(""), Err(InvalidHeaderNameError::Empty));

        for invalid in ["bad name", "bad:name", "bad\nname", "héader", "x/foo"] {
            assert_eq!(
                HeaderName::parse(invalid),
                Err(InvalidHeaderNameError::InvalidSyntax),
                "{invalid}"
            );
        }

        for blocked in BLOCKED_HEADER_NAMES {
            assert_eq!(
                HeaderName::parse(blocked),
                Err(InvalidHeaderNameError::Blocked(Str::from(*blocked))),
                "{blocked}"
            );
            let upper = blocked.cow_to_ascii_uppercase();
            assert_eq!(
                HeaderName::parse(upper.as_ref()),
                Err(InvalidHeaderNameError::Blocked(Str::from(*blocked))),
                "{upper}"
            );
            let env_suffix = upper.cow_replace('-', "_");
            assert_eq!(
                HeaderName::from_env_suffix(env_suffix.as_ref()),
                Err(InvalidHeaderNameError::Blocked(Str::from(*blocked))),
                "{env_suffix}"
            );
        }
    }

    #[test]
    fn header_value_validation_accepts_valid_and_redacts_errors() {
        let secret = validate_header_value("Bearer abc.123\tdef").unwrap();
        assert_eq!(secret.expose(), "Bearer abc.123\tdef");

        let empty = validate_header_value("").unwrap();
        assert_eq!(empty.expose(), "");
        for whitespace in [" leading", "trailing ", "\tleading", "trailing\t", "   "] {
            let err = validate_header_value(whitespace).unwrap_err();
            assert_eq!(err, InvalidHeaderValueError::LeadingOrTrailingWhitespace, "{whitespace:?}");
        }
        for with_newline in ["line1\r\nX-Evil: 1", "line1\nline2", "secret\n", "secret\r"] {
            let err = validate_header_value(with_newline).unwrap_err();
            assert_eq!(err, InvalidHeaderValueError::ContainsLineBreak, "{with_newline:?}");
            let msg = vt_str::format!("{err} {err:?}");
            assert!(!msg.contains("X-Evil") && !msg.contains("secret"), "{msg}");
        }
        for invalid in ["has\0null", "non-ascii-é", "del\x7f"] {
            let err = validate_header_value(invalid).unwrap_err();
            assert_eq!(err, InvalidHeaderValueError::InvalidCharacter, "{invalid:?}");
            let msg = vt_str::format!("{err} {err:?}");
            assert!(!msg.contains("null") && !msg.contains("non-ascii"), "{msg}");
        }
    }

    #[test]
    fn resolves_valid_headers_including_empty_values_without_url() {
        let resolved = resolve_remote(&json!({
            "headers": {
                "X-Tenant": "acme",
                "CF-Access-Client-Secret": "cf-secret",
                "X-Empty": "",
            }
        }))
        .unwrap();

        assert!(resolved.url.is_none());
        assert_eq!(resolved.headers.len(), 3);
        assert_eq!(resolved.headers[0].0.as_str(), "cf-access-client-secret");
        assert_eq!(resolved.headers[0].1.expose(), "cf-secret");
        assert_eq!(resolved.headers[1].0.as_str(), "x-empty");
        assert_eq!(resolved.headers[1].1.expose(), "");
        assert_eq!(resolved.headers[2].0.as_str(), "x-tenant");
        assert_eq!(resolved.headers[2].1.expose(), "acme");

        // Debug output must redact header values.
        let debug = vt_str::format!("{resolved:?}");
        assert!(
            !debug.contains("acme") && !debug.contains("cf-secret") && debug.contains("<redacted>"),
            "{debug}"
        );
    }

    #[test]
    fn rejects_non_string_header_values_during_deserialization() {
        for bad in [
            json!({ "headers": { "X-Foo": 123 } }),
            json!({ "headers": { "X-Foo": { "env": "FOO" } } }),
            json!({ "headers": { "X-Foo": ["a"] } }),
        ] {
            let err = serde_json::from_value::<UserRemoteCacheConfig>(bad.clone()).unwrap_err();
            assert!(!err.to_string().is_empty(), "{bad}");
        }

        // Values are redacted immediately upon deserialization.
        let parsed: UserRemoteCacheConfig =
            serde_json::from_value(json!({ "headers": { "X-Secret": "super-secret-value" } }))
                .unwrap();
        let debug = vt_str::format!("{parsed:?}");
        assert!(!debug.contains("super-secret-value") && debug.contains("<redacted>"), "{debug}");
    }

    #[test]
    fn rejects_case_insensitive_duplicate_header_names() {
        let err = resolve_remote(&json!({
            "headers": {
                "X-Token": "",
                "x-token": "two",
            }
        }))
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "duplicate remote cache header 'x-token': configured as both 'X-Token' and 'x-token'"
        );
    }

    #[test]
    fn rejects_invalid_and_blocked_header_names_in_config() {
        let blocked = resolve_remote(&json!({
            "headers": { "Content-Type": "" }
        }))
        .unwrap_err();
        assert!(matches!(
            blocked,
            ResolveGlobalCacheConfigError::InvalidHeaderName {
                error: InvalidHeaderNameError::Blocked(_),
                ..
            }
        ));

        let syntax = resolve_remote(&json!({
            "headers": { "Bad Header": "value" }
        }))
        .unwrap_err();
        assert!(matches!(
            syntax,
            ResolveGlobalCacheConfigError::InvalidHeaderName {
                error: InvalidHeaderNameError::InvalidSyntax,
                ..
            }
        ));
    }

    #[test]
    fn rejects_invalid_header_values_without_echoing_secret() {
        for bad_value in [" leading-secret", "secret\r\nX-Injected: 1", "secret-é"] {
            let err = resolve_remote(&json!({
                "headers": { "X-Api-Key": bad_value }
            }))
            .unwrap_err();
            assert!(
                matches!(err, ResolveGlobalCacheConfigError::InvalidHeaderValue { .. }),
                "{bad_value:?}: {err:?}"
            );
            let combined = vt_str::format!("{err} {err:?}");
            assert!(!combined.contains("secret") && !combined.contains("X-Injected"), "{combined}");
        }
    }

    #[test]
    fn rejects_header_names_exceeding_http_limit() {
        let max_len = "a".repeat(MAX_HEADER_NAME_LEN);
        assert!(HeaderName::parse(&max_len).is_ok());

        let too_long = "a".repeat(MAX_HEADER_NAME_LEN + 1);
        assert_eq!(HeaderName::parse(&too_long), Err(InvalidHeaderNameError::TooLong));
    }

    #[test]
    fn validates_remote_cache_url_and_redacts_errors() {
        for valid in [
            "http://127.0.0.1:8080/projects/test",
            "https://cache.example.com/projects/my-app",
            "https://cache.example.com",
        ] {
            let resolved = resolve_remote(&json!({ "url": valid })).unwrap();
            assert_eq!(resolved.url.as_deref(), Some(valid));
        }

        // Empty url counts as unset.
        let empty = resolve_remote(&json!({ "url": "" })).unwrap();
        assert!(empty.url.is_none());

        for bad in [
            "notaurl?token=super-secret",
            "cache.example/projects/test?token=super-secret",
            "ftp://user:super-secret@cache.example/projects/test",
            "https://",
        ] {
            let err = resolve_remote(&json!({ "url": bad })).unwrap_err();
            assert!(
                matches!(err, ResolveGlobalCacheConfigError::InvalidUrl { .. }),
                "{bad}: {err:?}"
            );
            let combined = vt_str::format!("{err} {err:?}");
            assert!(!combined.contains("super-secret"), "{combined}");
        }
    }

    #[test]
    fn rejects_unknown_keys_in_cache_and_remote_config() {
        let err = serde_json::from_value::<UserGlobalCacheConfig>(json!({
            "scripts": true,
            "bogus": 1,
        }))
        .unwrap_err();
        assert!(err.to_string().contains("unknown field `bogus`"), "{err}");

        let err = serde_json::from_value::<UserGlobalCacheConfig>(json!({
            "remote": {
                "url": "https://cache.example/projects/app",
                "mode": "read-write",
            }
        }))
        .unwrap_err();
        assert!(err.to_string().contains("unknown field `mode`"), "{err}");
    }
}
