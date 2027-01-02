//! Remote cache settings: the mode requested with `--remote-cache` or
//! `VP_REMOTE_CACHE`, and the access, branches, headers, and auth resolved for
//! each `vp run` level.

mod branches;

use std::{collections::BTreeMap, ffi::OsStr, fmt, sync::Arc};

use rustc_hash::FxHashMap;
use serde::{Serialize, Serializer, ser::SerializeMap as _};
use vt_casefold::EnvName;
use vt_graph::config::remote_cache::{
    HEADER_ENV_PREFIX, InvalidHeaderNameError, ResolvedGlobalRemoteCacheConfig,
    strip_header_env_prefix_case_insensitive, validate_endpoint_url, validate_header_value,
};
pub use vt_graph::config::remote_cache::{HeaderName, Secret};
use vt_path::AbsolutePath;
use vt_str::Str;

use self::branches::Branches;
pub use self::branches::NoUploadBranch;
use crate::Error;

pub(crate) const MODE_ENV: &str = "VP_REMOTE_CACHE";
const URL_ENV: &str = "VP_REMOTE_CACHE_URL";
/// Set in GitHub Actions jobs that can request OIDC tokens, which need
/// `permissions: id-token: write`.
const GITHUB_OIDC_REQUEST_URL_ENV: &str = "ACTIONS_ID_TOKEN_REQUEST_URL";
const GITHUB_OIDC_REQUEST_TOKEN_ENV: &str = "ACTIONS_ID_TOKEN_REQUEST_TOKEN";

/// Remote cache mode requested with `--remote-cache` or `VP_REMOTE_CACHE`.
/// `resolve` combines it with the endpoint into a [`ResolvedRemoteCacheConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RemoteCacheMode {
    Off,
    Read,
    ReadWrite,
}

impl RemoteCacheMode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Read => "read",
            Self::ReadWrite => "read-write",
        }
    }
}

/// Custom HTTP headers resolved for a `vp run` level's remote cache requests.
///
/// Header values are redacted in `Debug` output and serialized plans so
/// credentials never leak into logs or plan snapshots.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct RemoteCacheHeaders {
    entries: Arc<[(HeaderName, Secret)]>,
}

impl RemoteCacheHeaders {
    /// Construct from a sorted map of resolved headers.
    ///
    /// Taking [`BTreeMap`] guarantees entries are stored strictly sorted by
    /// unique canonical lowercase [`HeaderName`], so equality and hashing are
    /// order-independent and no duplicate header names can exist.
    #[must_use]
    pub fn new(entries: BTreeMap<HeaderName, Secret>) -> Self {
        Self { entries: entries.into_iter().collect() }
    }

    /// Returns `true` when no custom headers will be sent.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Resolved headers to send, sorted by canonical lowercase header name.
    #[must_use]
    pub fn entries(&self) -> &[(HeaderName, Secret)] {
        &self.entries
    }

    /// Shared handle to the resolved headers to send.
    #[must_use]
    pub const fn entries_arc(&self) -> &Arc<[(HeaderName, Secret)]> {
        &self.entries
    }
}

impl fmt::Debug for RemoteCacheHeaders {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteCacheHeaders").field("entries", &self.entries).finish()
    }
}

impl Serialize for RemoteCacheHeaders {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.entries.len()))?;
        for (name, value) in self.entries.iter() {
            map.serialize_entry(name.as_str(), value)?;
        }
        map.end()
    }
}

/// Remote cache endpoint, auth, branches, and custom headers resolved for a `vp run` level.
///
/// Resolved from the requested mode, `VP_REMOTE_CACHE_URL`, `cache.remote`,
/// `VP_REMOTE_CACHE_HEADER_*`, the envs that the auth and the branches use, and
/// the workspace's git repository.
#[derive(Debug, Clone, Serialize)]
pub struct ResolvedRemoteCacheConfig {
    /// Validated HTTP or HTTPS endpoint URL.
    pub url: Arc<str>,
    pub auth: RemoteCacheAuth,
    /// The branches whose results are read, in this order and without
    /// duplicates: the run's own, its base and the default branch.
    pub branches: Arc<[Str]>,
    /// The run's own branch, under which results are uploaded, or why they
    /// aren't. `None` in `read` mode.
    pub upload: Option<Result<Str, NoUploadBranch>>,
    /// Custom HTTP headers sent on every remote cache request.
    #[serde(skip_serializing_if = "RemoteCacheHeaders::is_empty")]
    pub headers: RemoteCacheHeaders,
}

/// How requests to the remote cache authenticate. It holds everything needed
/// to build the credentials, so nothing reads envs after planning.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum RemoteCacheAuth {
    /// Requests carry no credentials.
    Anonymous,
    /// Stores carry a GitHub Actions OIDC token.
    GithubOidc(GithubOidcAuth),
}

/// How stores get a GitHub Actions OIDC token: it's requested from
/// `request_url` with `request_token`, for `audience`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct GithubOidcAuth {
    pub request_url: Arc<str>,
    pub request_token: Secret,
    pub audience: Arc<str>,
}

/// Reads a control env. An empty value counts as unset, like a CI secret that
/// isn't available to the job.
fn env_value<'a>(
    envs: &'a FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
    name: &str,
) -> Option<&'a Arc<OsStr>> {
    envs.get(EnvName::from_ref(OsStr::new(name))).filter(|value| !value.is_empty())
}

/// Strip the `VP_REMOTE_CACHE_HEADER_` prefix according to platform env-name
/// case rules (exact uppercase on Unix, ASCII case-insensitive on Windows).
fn strip_header_env_prefix(name: &str) -> Option<&str> {
    if cfg!(windows) {
        strip_header_env_prefix_case_insensitive(name)
    } else {
        name.strip_prefix(HEADER_ENV_PREFIX)
    }
}

/// Resolves remote cache access for one `vp run` level from the envs visible at
/// that level and, for the branches, the git repository that `workspace_path`
/// is in. See `PlanContext::resolved_remote_cache` for what the envs include.
pub(crate) fn resolve(
    configured: &ResolvedGlobalRemoteCacheConfig,
    envs: &FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
    workspace_path: &AbsolutePath,
) -> Result<Option<ResolvedRemoteCacheConfig>, Error> {
    let mode = match env_value(envs, MODE_ENV) {
        None => None,
        Some(value) => Some(match value.to_str() {
            Some("off") => RemoteCacheMode::Off,
            Some("read") => RemoteCacheMode::Read,
            Some("read-write") => RemoteCacheMode::ReadWrite,
            _ => return Err(Error::InvalidRemoteCacheModeEnv(Arc::clone(value))),
        }),
    };
    if mode == Some(RemoteCacheMode::Off) {
        return Ok(None);
    }

    let url = match env_value(envs, URL_ENV) {
        Some(value) => {
            let raw = value.to_str().ok_or(Error::NonUtf8RemoteCacheUrlEnv)?;
            Some(
                validate_endpoint_url(raw)
                    .map_err(|error| Error::InvalidRemoteCacheUrlEnv { error })?,
            )
        }
        None => configured.url.as_ref().filter(|url| !url.is_empty()).cloned(),
    };

    let Some(url) = url else {
        return if mode.is_some() { Err(Error::MissingRemoteCacheEndpoint) } else { Ok(None) };
    };

    let headers = resolve_headers(configured, envs)?;
    let suppress_oidc = headers.entries().iter().any(|(name, _)| name.is_authorization());
    let auth = if suppress_oidc { RemoteCacheAuth::Anonymous } else { resolve_auth(&url, envs)? };
    let Branches { read: branches, write } = branches::resolve(envs, workspace_path);
    let upload = (mode == Some(RemoteCacheMode::ReadWrite)).then_some(write);

    Ok(Some(ResolvedRemoteCacheConfig { url, auth, branches, upload, headers }))
}

/// Resolves custom remote cache headers from `cache.remote.headers` and
/// `VP_REMOTE_CACHE_HEADER_<NAME>` environment variables.
fn resolve_headers(
    configured: &ResolvedGlobalRemoteCacheConfig,
    envs: &FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
) -> Result<RemoteCacheHeaders, Error> {
    let mut resolved: BTreeMap<HeaderName, Secret> =
        configured.headers.iter().map(|(header, value)| (header.clone(), value.clone())).collect();

    let mut env_header_entries: Vec<(Str, Option<Str>, &Arc<OsStr>)> = Vec::new();
    for (name, value) in envs {
        if let Some(name_str) = name.inner().to_str() {
            if let Some(suffix) = strip_header_env_prefix(name_str) {
                env_header_entries.push((Str::from(name_str), Some(Str::from(suffix)), value));
            }
        } else {
            let lossy = name.inner().to_string_lossy();
            if strip_header_env_prefix(lossy.as_ref()).is_some() {
                env_header_entries.push((Str::from(lossy.as_ref()), None, value));
            }
        }
    }
    env_header_entries.sort_by(|(a, _, _), (b, _, _)| a.cmp(b));

    let mut seen_env_headers: FxHashMap<HeaderName, Str> = FxHashMap::default();
    for (env_name, suffix, value) in env_header_entries {
        let header = match suffix {
            Some(suffix) => HeaderName::from_env_suffix(suffix.as_str()).map_err(|error| {
                Error::InvalidRemoteCacheHeaderEnvName { env_name: env_name.clone(), error }
            })?,
            None => {
                return Err(Error::InvalidRemoteCacheHeaderEnvName {
                    env_name,
                    error: InvalidHeaderNameError::InvalidSyntax,
                });
            }
        };

        if let Some(first) = seen_env_headers.insert(header.clone(), env_name.clone()) {
            return Err(Error::DuplicateRemoteCacheHeaderEnv { header, first, second: env_name });
        }

        let raw = value.to_str().ok_or_else(|| Error::NonUtf8RemoteCacheHeaderEnv {
            header: header.clone(),
            env_name: env_name.clone(),
        })?;
        let secret = validate_header_value(raw).map_err(|error| {
            Error::InvalidRemoteCacheHeaderEnvValue {
                header: header.clone(),
                env_name: env_name.clone(),
                error,
            }
        })?;
        resolved.insert(header, secret);
    }

    Ok(RemoteCacheHeaders::new(resolved))
}

/// Resolves how requests to `url` authenticate from the envs visible at the
/// `vp run` level. In a GitHub Actions job that can request OIDC tokens,
/// stores carry a token whose audience is `url` without a trailing slash.
/// Otherwise requests are anonymous.
fn resolve_auth(
    url: &str,
    envs: &FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
) -> Result<RemoteCacheAuth, Error> {
    let (Some(request_url), Some(request_token)) = (
        env_value(envs, GITHUB_OIDC_REQUEST_URL_ENV),
        env_value(envs, GITHUB_OIDC_REQUEST_TOKEN_ENV),
    ) else {
        return Ok(RemoteCacheAuth::Anonymous);
    };
    let utf8 = |name: &'static str, value: &OsStr| {
        value.to_str().map(Arc::from).ok_or(Error::NonUtf8RemoteCacheAuthEnv(name))
    };
    Ok(RemoteCacheAuth::GithubOidc(GithubOidcAuth {
        request_url: utf8(GITHUB_OIDC_REQUEST_URL_ENV, request_url)?,
        request_token: Secret::new(utf8(GITHUB_OIDC_REQUEST_TOKEN_ENV, request_token)?),
        audience: Arc::from(url.trim_end_matches('/')),
    }))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use vt_graph::config::remote_cache::InvalidHeaderValueError;

    use super::*;

    /// [`super::resolve`] in a workspace without a git repository.
    fn resolve(
        configured: &ResolvedGlobalRemoteCacheConfig,
        envs: &FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
    ) -> Result<Option<ResolvedRemoteCacheConfig>, Error> {
        let dir = tempfile::tempdir().unwrap();
        // The temp directory may be in a repository. This ends the search.
        std::fs::write(dir.path().join(".git"), "gitdir: none").unwrap();
        super::resolve(configured, envs, AbsolutePath::new(dir.path()).unwrap())
    }

    fn envs<'a>(
        pairs: impl IntoIterator<Item = (&'a str, &'a OsStr)>,
    ) -> FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>> {
        pairs
            .into_iter()
            .map(|(name, value)| {
                (EnvName::new(Arc::<OsStr>::from(OsStr::new(name))), Arc::<OsStr>::from(value))
            })
            .collect()
    }

    fn non_utf8_secret() -> OsString {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt as _;
            OsString::from_vec(b"secret\xff".to_vec())
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt as _;
            // "secret" followed by an unpaired surrogate.
            OsString::from_wide(&[0x73, 0x65, 0x63, 0x72, 0x65, 0x74, 0xD800])
        }
    }

    fn configured_with_headers(
        url: Option<&str>,
        headers: Vec<(&str, &str)>,
    ) -> ResolvedGlobalRemoteCacheConfig {
        ResolvedGlobalRemoteCacheConfig {
            url: url.map(Arc::from),
            headers: headers
                .into_iter()
                .map(|(name, value)| {
                    (HeaderName::parse(name).unwrap(), Secret::new(Arc::from(value)))
                })
                .collect(),
        }
    }

    #[test]
    fn reads_envs_by_platform_name_rules() {
        let lower_envs = envs([
            ("vp_remote_cache", OsStr::new("read-write")),
            ("vp_remote_cache_url", OsStr::new("https://cache.example")),
            ("vp_remote_cache_header_x_custom", OsStr::new("val")),
        ]);
        let resolved = resolve(&ResolvedGlobalRemoteCacheConfig::default(), &lower_envs).unwrap();
        if cfg!(windows) {
            let resolved = resolved.unwrap();
            assert!(resolved.upload.is_some());
            assert_eq!(&*resolved.url, "https://cache.example");
            assert_eq!(resolved.headers.entries().len(), 1);
            assert_eq!(resolved.headers.entries()[0].0.as_str(), "x-custom");
            assert_eq!(resolved.headers.entries()[0].1.expose(), "val");
        } else {
            assert!(resolved.is_none());
        }

        // With an active remote cache URL, a lowercase header prefix is ignored on Unix
        // and matched on Windows.
        let active_with_lower_header = envs([
            ("VP_REMOTE_CACHE_URL", OsStr::new("https://cache.example")),
            ("vp_remote_cache_header_x_custom", OsStr::new("val")),
        ]);
        let resolved =
            resolve(&ResolvedGlobalRemoteCacheConfig::default(), &active_with_lower_header)
                .unwrap()
                .unwrap();
        if cfg!(windows) {
            assert_eq!(resolved.headers.entries().len(), 1);
            assert_eq!(resolved.headers.entries()[0].0.as_str(), "x-custom");
            assert_eq!(resolved.headers.entries()[0].1.expose(), "val");
        } else {
            assert!(resolved.headers.is_empty());
        }
    }

    #[test]
    fn github_oidc_token_is_redacted() {
        let envs = envs([
            ("VP_REMOTE_CACHE_URL", OsStr::new("https://cache.example/projects/test/")),
            ("ACTIONS_ID_TOKEN_REQUEST_URL", OsStr::new("https://token.example/?api-version=2.0")),
            ("ACTIONS_ID_TOKEN_REQUEST_TOKEN", OsStr::new("request-token")),
        ]);
        let auth =
            resolve(&ResolvedGlobalRemoteCacheConfig::default(), &envs).unwrap().unwrap().auth;
        let RemoteCacheAuth::GithubOidc(github_oidc) = &auth else {
            panic!("expected GitHub OIDC, got {auth:?}");
        };
        assert_eq!(&*github_oidc.request_url, "https://token.example/?api-version=2.0");
        assert_eq!(github_oidc.request_token.expose(), "request-token");
        assert_eq!(&*github_oidc.audience, "https://cache.example/projects/test");

        let debug = vt_str::format!("{auth:?}");
        let serialized = serde_json::to_string(&auth).unwrap();
        for output in [debug.as_str(), &serialized] {
            assert!(!output.contains("request-token") && output.contains("<redacted>"), "{output}");
        }
    }

    #[test]
    fn non_utf8_auth_env_fails_without_showing_its_value() {
        let token = non_utf8_secret();
        let envs = envs([
            ("VP_REMOTE_CACHE_URL", OsStr::new("https://cache.example")),
            ("ACTIONS_ID_TOKEN_REQUEST_URL", OsStr::new("https://token.example")),
            ("ACTIONS_ID_TOKEN_REQUEST_TOKEN", token.as_os_str()),
        ]);
        let error = resolve(&ResolvedGlobalRemoteCacheConfig::default(), &envs).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Invalid value for ACTIONS_ID_TOKEN_REQUEST_TOKEN: not valid UTF-8"
        );
    }

    #[test]
    fn resolves_config_headers_and_env_overrides() {
        let configured = configured_with_headers(
            Some("https://cache.example/projects/test"),
            vec![("CF-Access-Client-Id", "id-cfg"), ("CF-Access-Client-Secret", "secret-cfg")],
        );
        let envs = envs([
            ("VP_REMOTE_CACHE_HEADER_CF_ACCESS_CLIENT_ID", OsStr::new("id-override")),
            ("VP_REMOTE_CACHE_HEADER_X_EXTRA", OsStr::new("extra-val")),
            ("VP_REMOTE_CACHE_HEADER_X_EMPTY", OsStr::new("")),
        ]);

        let resolved = resolve(&configured, &envs).unwrap().unwrap();
        let entries: Vec<(&str, &str)> =
            resolved.headers.entries().iter().map(|(k, v)| (k.as_str(), v.expose())).collect();
        assert_eq!(
            entries,
            [
                ("cf-access-client-id", "id-override"),
                ("cf-access-client-secret", "secret-cfg"),
                ("x-empty", ""),
                ("x-extra", "extra-val"),
            ]
        );

        // Values must be redacted in Debug and JSON serialization.
        let debug = vt_str::format!("{:?}", resolved.headers);
        let json = serde_json::to_string(&resolved).unwrap();
        for text in [debug.as_str(), json.as_str()] {
            for secret in ["id-override", "secret-cfg", "extra-val"] {
                assert!(!text.contains(secret), "{text}");
            }
            assert!(text.contains("<redacted>"), "{text}");
        }
    }

    #[test]
    fn empty_env_override_sets_empty_header_value() {
        let configured =
            configured_with_headers(Some("https://cache.example"), vec![("X-Tenant", "acme")]);
        let envs = envs([("VP_REMOTE_CACHE_HEADER_X_TENANT", OsStr::new(""))]);

        let resolved = resolve(&configured, &envs).unwrap().unwrap();
        assert_eq!(resolved.headers.entries().len(), 1);
        assert_eq!(resolved.headers.entries()[0].0.as_str(), "x-tenant");
        assert_eq!(resolved.headers.entries()[0].1.expose(), "");
    }

    #[test]
    fn disabled_remote_cache_skips_header_env_validation() {
        let envs = envs([
            ("VP_REMOTE_CACHE", OsStr::new("off")),
            ("VP_REMOTE_CACHE_URL", OsStr::new("https://cache.example")),
            ("VP_REMOTE_CACHE_HEADER_CONTENT_TYPE", OsStr::new("bad\r\nvalue")),
        ]);
        assert!(resolve(&ResolvedGlobalRemoteCacheConfig::default(), &envs).unwrap().is_none());
    }

    #[test]
    fn rejects_invalid_duplicate_and_non_utf8_header_envs_without_leaking_values() {
        // Empty suffix
        let err = resolve(
            &ResolvedGlobalRemoteCacheConfig::default(),
            &envs([
                ("VP_REMOTE_CACHE_URL", OsStr::new("https://cache.example")),
                ("VP_REMOTE_CACHE_HEADER_", OsStr::new("secret")),
            ]),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            Error::InvalidRemoteCacheHeaderEnvName { error: InvalidHeaderNameError::Empty, .. }
        ));

        // Blocked header
        let err = resolve(
            &ResolvedGlobalRemoteCacheConfig::default(),
            &envs([
                ("VP_REMOTE_CACHE_URL", OsStr::new("https://cache.example")),
                ("VP_REMOTE_CACHE_HEADER_CONTENT_TYPE", OsStr::new("text/plain")),
            ]),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            Error::InvalidRemoteCacheHeaderEnvName {
                error: InvalidHeaderNameError::Blocked(_),
                ..
            }
        ));

        // Duplicate normalizing to the same header (`_` vs `-`)
        let err = resolve(
            &ResolvedGlobalRemoteCacheConfig::default(),
            &envs([
                ("VP_REMOTE_CACHE_URL", OsStr::new("https://cache.example")),
                ("VP_REMOTE_CACHE_HEADER_X_FOO", OsStr::new("one")),
                ("VP_REMOTE_CACHE_HEADER_X-FOO", OsStr::new("two")),
            ]),
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "Duplicate remote cache header 'x-foo': set by both 'VP_REMOTE_CACHE_HEADER_X-FOO' and 'VP_REMOTE_CACHE_HEADER_X_FOO'"
        );

        // Non-UTF-8 value
        let secret = non_utf8_secret();
        let err = resolve(
            &ResolvedGlobalRemoteCacheConfig::default(),
            &envs([
                ("VP_REMOTE_CACHE_URL", OsStr::new("https://cache.example")),
                ("VP_REMOTE_CACHE_HEADER_X_TOKEN", secret.as_os_str()),
            ]),
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "Invalid value for VP_REMOTE_CACHE_HEADER_X_TOKEN (remote cache header 'x-token'): not valid UTF-8"
        );

        // Invalid header value (CRLF injection) must never echo value
        let err = resolve(
            &ResolvedGlobalRemoteCacheConfig::default(),
            &envs([
                ("VP_REMOTE_CACHE_URL", OsStr::new("https://cache.example")),
                ("VP_REMOTE_CACHE_HEADER_X_TOKEN", OsStr::new("top-secret\r\nX-Evil: 1")),
            ]),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            Error::InvalidRemoteCacheHeaderEnvValue {
                error: InvalidHeaderValueError::ContainsLineBreak,
                ..
            }
        ));
        let rendered = vt_str::format!("{err} {err:?}");
        assert!(!rendered.contains("top-secret") && !rendered.contains("X-Evil"), "{rendered}");

        // Trailing newline (common in CI secrets / `$(cat file)`) produces a clear line-break error
        let err = resolve(
            &ResolvedGlobalRemoteCacheConfig::default(),
            &envs([
                ("VP_REMOTE_CACHE_URL", OsStr::new("https://cache.example")),
                ("VP_REMOTE_CACHE_HEADER_X_TOKEN", OsStr::new("my-secret-token\n")),
            ]),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            Error::InvalidRemoteCacheHeaderEnvValue {
                error: InvalidHeaderValueError::ContainsLineBreak,
                ..
            }
        ));
        let rendered = vt_str::format!("{err} {err:?}");
        assert!(!rendered.contains("my-secret-token"), "{rendered}");
    }

    #[test]
    fn authorization_suppresses_oidc_while_other_headers_compose() {
        let oidc_envs = [
            ("VP_REMOTE_CACHE_URL", OsStr::new("https://cache.example/projects/test")),
            ("ACTIONS_ID_TOKEN_REQUEST_URL", OsStr::new("https://token.example/?api-version=2.0")),
            ("ACTIONS_ID_TOKEN_REQUEST_TOKEN", OsStr::new("request-token")),
        ];

        // Non-Authorization header composes with GithubOidc.
        let resolved = resolve(
            &ResolvedGlobalRemoteCacheConfig::default(),
            &envs(
                oidc_envs
                    .into_iter()
                    .chain([("VP_REMOTE_CACHE_HEADER_CF_ACCESS_CLIENT_ID", OsStr::new("id"))]),
            ),
        )
        .unwrap()
        .unwrap();
        assert!(matches!(resolved.auth, RemoteCacheAuth::GithubOidc(_)));

        // Non-empty VP_REMOTE_CACHE_HEADER_AUTHORIZATION suppresses GithubOidc.
        let resolved = resolve(
            &ResolvedGlobalRemoteCacheConfig::default(),
            &envs(
                oidc_envs
                    .into_iter()
                    .chain([("VP_REMOTE_CACHE_HEADER_AUTHORIZATION", OsStr::new("Bearer static"))]),
            ),
        )
        .unwrap()
        .unwrap();
        assert_eq!(resolved.auth, RemoteCacheAuth::Anonymous);

        // Empty VP_REMOTE_CACHE_HEADER_AUTHORIZATION is still a valid HTTP header and suppresses GithubOidc.
        let resolved = resolve(
            &ResolvedGlobalRemoteCacheConfig::default(),
            &envs(
                oidc_envs
                    .into_iter()
                    .chain([("VP_REMOTE_CACHE_HEADER_AUTHORIZATION", OsStr::new(""))]),
            ),
        )
        .unwrap()
        .unwrap();
        assert_eq!(resolved.auth, RemoteCacheAuth::Anonymous);
        assert_eq!(resolved.headers.entries().len(), 1);
        assert_eq!(resolved.headers.entries()[0].0.as_str(), "authorization");
        assert_eq!(resolved.headers.entries()[0].1.expose(), "");

        // Authorization in config suppresses GithubOidc.
        let configured =
            configured_with_headers(None, vec![("Authorization", "Bearer from-config")]);
        let resolved = resolve(&configured, &envs(oidc_envs)).unwrap().unwrap();
        assert_eq!(resolved.auth, RemoteCacheAuth::Anonymous);
        assert_eq!(resolved.headers.entries().len(), 1);
    }

    #[test]
    fn duplicate_env_header_spellings_conflict_even_when_empty() {
        let err = resolve(
            &ResolvedGlobalRemoteCacheConfig::default(),
            &envs([
                ("VP_REMOTE_CACHE_URL", OsStr::new("https://cache.example")),
                ("VP_REMOTE_CACHE_HEADER_X_FOO", OsStr::new("")),
                ("VP_REMOTE_CACHE_HEADER_X-FOO", OsStr::new("real-value")),
            ]),
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "Duplicate remote cache header 'x-foo': set by both 'VP_REMOTE_CACHE_HEADER_X-FOO' and 'VP_REMOTE_CACHE_HEADER_X_FOO'"
        );
    }

    #[test]
    fn rejects_invalid_url_env_without_leaking_credentials_unless_off() {
        for bad in [
            "notaurl?token=super-secret",
            "cache.example/projects/test",
            "ftp://user:super-secret@cache.example/projects/test",
            "https://",
        ] {
            let err = resolve(
                &ResolvedGlobalRemoteCacheConfig::default(),
                &envs([("VP_REMOTE_CACHE_URL", OsStr::new(bad))]),
            )
            .unwrap_err();
            assert!(matches!(err, Error::InvalidRemoteCacheUrlEnv { .. }), "{bad}: {err:?}");
            let combined = vt_str::format!("{err} {err:?}");
            assert!(!combined.contains("super-secret"), "{combined}");
        }

        let bad_utf8 = non_utf8_secret();
        let err = resolve(
            &ResolvedGlobalRemoteCacheConfig::default(),
            &envs([("VP_REMOTE_CACHE_URL", bad_utf8.as_os_str())]),
        )
        .unwrap_err();
        assert!(matches!(err, Error::NonUtf8RemoteCacheUrlEnv), "{err:?}");

        // Explicit `off` disables remote caching even if VP_REMOTE_CACHE_URL is invalid.
        let off = resolve(
            &ResolvedGlobalRemoteCacheConfig::default(),
            &envs([
                ("VP_REMOTE_CACHE", OsStr::new("off")),
                ("VP_REMOTE_CACHE_URL", OsStr::new("notaurl")),
            ]),
        )
        .unwrap();
        assert!(off.is_none());
    }
}
