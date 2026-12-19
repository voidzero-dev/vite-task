use std::{
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    sync::Arc,
    thread,
};

use fspy_ipc_str::IpcStr;
use rustc_hash::FxHashMap;
use tokio::runtime::Builder;
use vt_casefold::EnvName;
use vt_client::{Client, GetEnvsQuery};
use vt_ipc_shared::{EnvQuery as RawEnvQuery, GetEnvResponse, Request};
use vt_server::{EnvQuery, Error, Recorder, Reports, ServerHandle, serve};
use vt_socket_ipc::Client as RawStream;

fn env_map(pairs: &[(&str, &str)]) -> FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>> {
    pairs
        .iter()
        .map(|(k, v)| {
            (EnvName::new(Arc::<OsStr>::from(OsStr::new(k))), Arc::<OsStr>::from(OsStr::new(v)))
        })
        .collect()
}

fn run_with_server<F>(
    envs: FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
    client_work: F,
) -> Result<Reports, Error>
where
    F: FnOnce(Vec<(&'static OsStr, OsString)>) + Send + 'static,
{
    let recorder = Recorder::new(Arc::new(envs));

    let rt = Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async move {
        let (envs, ServerHandle { driver, stop_accepting }) = serve(recorder).expect("bind server");
        let envs: Vec<_> = envs.collect();

        let client = async move {
            tokio::task::spawn_blocking(move || client_work(envs))
                .await
                .expect("client work panicked");
            stop_accepting.signal();
        };

        let (result, ()) = tokio::join!(driver, client);
        result.map(Recorder::into_reports)
    })
}

fn connect(envs: &[(&'static OsStr, OsString)]) -> Client {
    Client::from_envs(envs.iter().map(|(k, v)| (k, v)))
        .expect("connect")
        .expect("serve should yield an IPC env")
}

/// Force a round-trip so the server has definitely processed every prior
/// fire-and-forget frame on this connection: frames on a single stream are
/// read sequentially, so once the server answers a `get_env` everything
/// before it must already have been dispatched to the handler.
fn flush(client: &Client) {
    let _ = client.get_env(OsStr::new("__VP_TEST_FLUSH__"), false).unwrap();
}

/// Opens a stream that speaks the wire protocol directly.
///
/// Every raw client must wait for the server — a response, or the close that
/// follows a protocol error — before its work ends. On Windows the client
/// reaches a pipe instance before the server's `accept` sees it, so a client
/// that waits for nothing can finish while its connection is still unaccepted,
/// and the server drops that instance, frames and all, when it stops
/// accepting. Waiting is what puts the connection in the server's hands.
fn connect_raw(name: &OsStr) -> RawStream {
    RawStream::connect(name).expect("connect raw")
}

fn send_frame(stream: &mut RawStream, request: &Request<'_>) {
    let bytes = wincode::serialize(request).expect("serialize");
    let len = u32::try_from(bytes.len()).expect("frame length fits u32");
    stream.write_all(&len.to_le_bytes()).expect("write len");
    stream.write_all(&bytes).expect("write body");
    stream.flush().expect("flush");
}

fn recv_response_len(stream: &mut RawStream) -> usize {
    let mut len_bytes = [0u8; 4];
    stream.read_exact(&mut len_bytes).expect("read len");
    u32::from_le_bytes(len_bytes) as usize
}

fn recv_get_env_response(stream: &mut RawStream) -> GetEnvResponse {
    let len = recv_response_len(stream);
    let mut buf = vec![0; len];
    stream.read_exact(&mut buf).expect("read body");
    wincode::deserialize_exact(&buf).expect("deserialize response")
}

#[test]
fn single_client_fire_and_forget() {
    #[cfg(unix)]
    let (in_path, out_path) = ("/tmp/in.txt", "/tmp/out.txt");
    #[cfg(windows)]
    let (in_path, out_path) = (r"C:\tmp\in.txt", r"C:\tmp\out.txt");

    let reports = run_with_server(env_map(&[]), |envs| {
        let client = connect(&envs);
        client.ignore_input(OsStr::new(in_path)).unwrap();
        client.ignore_output(OsStr::new(out_path)).unwrap();
        // Temporary workaround: the client currently ignores disableCache so
        // tools cannot opt out at configuration time before they perform the
        // operation that actually makes a task uncacheable.
        client.disable_cache().unwrap();
        flush(&client);
    })
    .expect("driver returned error");

    let inputs: Vec<_> = reports.ignored_inputs.iter().map(|p| p.as_path().as_os_str()).collect();
    let outputs: Vec<_> = reports.ignored_outputs.iter().map(|p| p.as_path().as_os_str()).collect();
    assert_eq!(inputs, vec![OsStr::new(in_path)]);
    assert_eq!(outputs, vec![OsStr::new(out_path)]);
    assert!(!reports.cache_disabled);
}

#[test]
fn raw_disable_cache_request_disables_cache() {
    let reports = run_with_server(env_map(&[]), |envs| {
        let name = &envs[0].1;
        let mut stream = connect_raw(name);
        send_frame(&mut stream, &Request::DisableCache);
        let flush_name: Box<IpcStr> = OsStr::new("__VP_TEST_FLUSH__").into();
        send_frame(&mut stream, &Request::GetEnv { name: &flush_name, tracked: false });
        let _ = recv_get_env_response(&mut stream);
    })
    .expect("driver returned error");

    assert!(reports.cache_disabled);
}

/// A client that dies while the server is answering it must end only its own
/// stream. The work the server already did stays recorded, another client
/// keeps being served across the death, and the driver still finishes clean.
#[test]
fn client_gone_mid_response_only_ends_its_own_stream() {
    const ENV_COUNT: usize = 4096;

    // Enough env entries that the answer cannot fit any pipe buffer, so the
    // server can only finish writing it after the asking client reads — and
    // that client never will.
    let mut envs = FxHashMap::default();
    for i in 0..ENV_COUNT {
        let mut key = OsString::from("VP_TEST_");
        key.push(i.to_string());
        envs.insert(
            EnvName::new(Arc::<OsStr>::from(&*key)),
            Arc::<OsStr>::from(OsStr::new(&*"v".repeat(64))),
        );
    }
    envs.insert(
        EnvName::new(Arc::<OsStr>::from(OsStr::new("SURVIVOR"))),
        Arc::<OsStr>::from(OsStr::new("alive")),
    );

    let reports = run_with_server(envs, |envs| {
        // A well-behaved client, connected before the other one dies and used
        // after, so its stream spans the death.
        let survivor = connect(&envs);

        let mut doomed = connect_raw(&envs[0].1);
        send_frame(
            &mut doomed,
            &Request::GetEnvs { query: RawEnvQuery::Prefix("VP_TEST_"), tracked: true },
        );
        // Take the answer's length and nothing else. Those four bytes arrive
        // only once the server has read the request, looked every env up, and
        // started writing; the body behind them outgrows every pipe buffer, so
        // that write is still waiting for a reader on the line below.
        let len = recv_response_len(&mut doomed);
        assert!(len > 64 * 1024, "answer must outgrow the pipe buffers, got {len} bytes");

        // Nobody has read that body, so the write is still unfinished right
        // now. A stuck client must not hold up anyone else.
        let stuck = survivor.get_env(OsStr::new("SURVIVOR"), false).unwrap();
        assert_eq!(stuck.as_deref(), Some(OsStr::new("alive")));

        drop(doomed);

        // And the same stream keeps working once the other one is dead.
        let found = survivor.get_env(OsStr::new("SURVIVOR"), true).unwrap();
        assert_eq!(found.as_deref(), Some(OsStr::new("alive")));
    })
    .expect("driver must survive the dead client");

    // The dead client's request was handled; only its answer went nowhere.
    let answered = reports
        .tracked_get_envs
        .get(&EnvQuery::Prefix(Arc::from("VP_TEST_")))
        .expect("the dead client's query reached the handler");
    assert_eq!(answered.matches.len(), ENV_COUNT);

    // The other stream was untouched by the death.
    let served = reports
        .tracked_get_env
        .get(EnvName::from_ref(OsStr::new("SURVIVOR")))
        .expect("survivor recorded");
    assert_eq!(served.as_deref(), Some(OsStr::new("alive")));
}

#[test]
fn get_env_found_and_not_found() {
    let reports = run_with_server(env_map(&[("NODE_ENV", "production")]), |envs| {
        let client = connect(&envs);
        let present = client.get_env(OsStr::new("NODE_ENV"), true).unwrap();
        assert_eq!(present.as_deref(), Some(OsStr::new("production")));
        let missing = client.get_env(OsStr::new("MISSING"), false).unwrap();
        assert!(missing.is_none());
    })
    .expect("driver returned error");

    assert!(!reports.cache_disabled);
    let node = reports
        .tracked_get_env
        .get(EnvName::from_ref(OsStr::new("NODE_ENV")))
        .expect("NODE_ENV recorded");
    assert_eq!(node.as_deref(), Some(OsStr::new("production")));

    assert!(
        !reports.tracked_get_env.contains_key(EnvName::from_ref(OsStr::new("MISSING"))),
        "untracked getEnv calls are not recorded"
    );
}

#[test]
fn get_env_untracked_then_tracked_records_once() {
    let reports = run_with_server(env_map(&[("NODE_ENV", "production")]), |envs| {
        let client = connect(&envs);
        let a = client.get_env(OsStr::new("NODE_ENV"), false).unwrap();
        let b = client.get_env(OsStr::new("NODE_ENV"), true).unwrap();
        let c = client.get_env(OsStr::new("NODE_ENV"), false).unwrap();
        for v in [a, b, c] {
            assert_eq!(v.as_deref(), Some(OsStr::new("production")));
        }
    })
    .expect("driver returned error");

    let node =
        reports.tracked_get_env.get(EnvName::from_ref(OsStr::new("NODE_ENV"))).expect("recorded");
    assert_eq!(node.as_deref(), Some(OsStr::new("production")));
}

#[test]
fn concurrent_clients() {
    #[cfg(unix)]
    let paths = ["/tmp/worker_0", "/tmp/worker_1", "/tmp/worker_2", "/tmp/worker_3"];
    #[cfg(windows)]
    let paths = [r"C:\tmp\worker_0", r"C:\tmp\worker_1", r"C:\tmp\worker_2", r"C:\tmp\worker_3"];

    let reports = run_with_server(env_map(&[("SHARED", "value")]), move |envs| {
        let threads: Vec<_> = paths
            .iter()
            .map(|path| {
                let envs = envs.clone();
                let path = *path;
                thread::spawn(move || {
                    let client = connect(&envs);
                    client.ignore_input(OsStr::new(path)).unwrap();
                    let value = client.get_env(OsStr::new("SHARED"), true).unwrap();
                    assert_eq!(value.as_deref(), Some(OsStr::new("value")));
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
    })
    .expect("driver returned error");

    assert!(!reports.cache_disabled);
    assert_eq!(reports.ignored_inputs.len(), 4);
    let shared =
        reports.tracked_get_env.get(EnvName::from_ref(OsStr::new("SHARED"))).expect("recorded");
    assert_eq!(shared.as_deref(), Some(OsStr::new("value")));
}

#[test]
fn relative_input_joined_with_cwd() {
    let cwd = vt_path::current_dir().expect("cwd");
    let expected = cwd.as_path().join("sub/file.txt");

    let reports = run_with_server(env_map(&[]), |envs| {
        let client = connect(&envs);
        client.ignore_input(OsStr::new("sub/file.txt")).unwrap();
        flush(&client);
    })
    .expect("driver returned error");

    let inputs: Vec<_> = reports.ignored_inputs.iter().map(|p| p.as_path().as_os_str()).collect();
    assert_eq!(inputs, vec![expected.as_os_str()]);
}

#[test]
fn server_returns_error_on_non_absolute_path() {
    let err = run_with_server(env_map(&[]), |envs| {
        let name = &envs[0].1;
        let mut stream = connect_raw(name);

        let ns: Box<IpcStr> = OsStr::new("relative/path").into();
        send_frame(&mut stream, &Request::IgnoreInput(&ns));

        let mut buf = [0u8; 1];
        let read_err = stream.read_exact(&mut buf).expect_err("server should close connection");
        assert_eq!(read_err.kind(), io::ErrorKind::UnexpectedEof);
    })
    .expect_err("driver should surface the protocol error");

    assert_eq!(err.to_string(), "non-absolute path from the task: relative/path");

    match err {
        Error::NonAbsolutePath { path } => {
            assert_eq!(path, OsStr::new("relative/path"));
        }
        other => panic!("unexpected error variant: {other:?}"),
    }
}

#[test]
fn get_envs_returns_matching_entries() {
    let reports = run_with_server(
        env_map(&[("PROBE_A", "alpha"), ("PROBE_B", "beta"), ("UNRELATED", "noise")]),
        |envs| {
            let client = connect(&envs);
            let matches = client.get_envs(GetEnvsQuery::Glob("PROBE_*"), true).unwrap();
            assert_eq!(matches.len(), 2);
            assert_eq!(
                matches.get(OsStr::new("PROBE_A")).map(AsRef::as_ref),
                Some(OsStr::new("alpha"))
            );
            assert_eq!(
                matches.get(OsStr::new("PROBE_B")).map(AsRef::as_ref),
                Some(OsStr::new("beta"))
            );
            assert!(!matches.contains_key(OsStr::new("UNRELATED")));
        },
    )
    .expect("driver returned error");

    assert!(!reports.cache_disabled);
    let glob =
        reports.tracked_get_envs.get(&EnvQuery::Glob(Arc::from("PROBE_*"))).expect("glob recorded");
    assert_eq!(glob.matches.len(), 2);
}

#[test]
fn get_envs_prefix_treats_star_literally() {
    let reports = run_with_server(
        env_map(&[
            ("PROBE_*A", "literal"),
            ("PROBE_XA", "wildcard if interpreted as glob"),
            ("PROBE_A", "also wildcard if interpreted as glob"),
        ]),
        |envs| {
            let client = connect(&envs);
            let matches = client.get_envs(GetEnvsQuery::Prefix("PROBE_*"), true).unwrap();
            assert_eq!(matches.len(), 1);
            assert_eq!(
                matches.get(OsStr::new("PROBE_*A")).map(AsRef::as_ref),
                Some(OsStr::new("literal"))
            );
        },
    )
    .expect("driver returned error");

    let prefix = reports
        .tracked_get_envs
        .get(&EnvQuery::Prefix(Arc::from("PROBE_*")))
        .expect("prefix query recorded");
    assert_eq!(prefix.matches.len(), 1);
}

#[test]
fn get_envs_empty_match_set_is_returned() {
    let reports = run_with_server(env_map(&[("FOO", "x"), ("BAR", "y")]), |envs| {
        let client = connect(&envs);
        let matches = client.get_envs(GetEnvsQuery::Glob("PROBE_*"), false).unwrap();
        assert!(matches.is_empty());
    })
    .expect("driver returned error");

    assert!(!reports.cache_disabled);
    assert!(
        !reports.tracked_get_envs.contains_key(&EnvQuery::Glob(Arc::from("PROBE_*"))),
        "untracked getEnvs calls are not recorded"
    );
}

#[test]
fn get_envs_untracked_then_tracked_records_once() {
    let reports = run_with_server(env_map(&[("PROBE_A", "alpha")]), |envs| {
        let client = connect(&envs);
        let first = client.get_envs(GetEnvsQuery::Glob("PROBE_*"), false).unwrap();
        let second = client.get_envs(GetEnvsQuery::Glob("PROBE_*"), true).unwrap();
        let third = client.get_envs(GetEnvsQuery::Glob("PROBE_*"), false).unwrap();
        assert_eq!(first, second);
        assert_eq!(second, third);
    })
    .expect("driver returned error");

    let glob =
        reports.tracked_get_envs.get(&EnvQuery::Glob(Arc::from("PROBE_*"))).expect("glob recorded");
    assert_eq!(glob.matches.len(), 1);
}

#[test]
fn get_envs_invalid_pattern_surfaces_error() {
    let err = run_with_server(env_map(&[]), |envs| {
        let client = connect(&envs);
        let send_err = client
            .get_envs(GetEnvsQuery::Glob("{unclosed"), true)
            .expect_err("server should reject");
        assert_eq!(send_err.kind(), io::ErrorKind::UnexpectedEof);
    })
    .expect_err("driver should surface the protocol error");

    match err {
        Error::InvalidGlob(inner) => {
            assert_eq!(inner.pattern.as_ref(), "{unclosed");
        }
        other => panic!("unexpected error variant: {other:?}"),
    }
}

#[test]
fn env_names_match_by_platform_rules() {
    let reports = run_with_server(env_map(&[("Probe_A", "alpha")]), |envs| {
        let client = connect(&envs);
        let upper = client.get_env(OsStr::new("PROBE_A"), true).unwrap();
        let lower = client.get_env(OsStr::new("probe_a"), true).unwrap();
        let matches = client.get_envs(GetEnvsQuery::Prefix("PROBE_"), false).unwrap();
        if cfg!(windows) {
            assert_eq!(upper.as_deref(), Some(OsStr::new("alpha")));
            assert_eq!(lower.as_deref(), Some(OsStr::new("alpha")));
            assert_eq!(matches.len(), 1);
        } else {
            assert_eq!(upper, None);
            assert_eq!(lower, None);
            assert!(matches.is_empty());
        }
    })
    .expect("driver returned error");

    // Both requests name the same variable on Windows, so only the first
    // spelling is recorded.
    let recorded: Vec<&OsStr> =
        reports.tracked_get_env.keys().map(|name| &**name.inner()).collect();
    if cfg!(windows) {
        assert_eq!(recorded, [OsStr::new("PROBE_A")]);
    } else {
        assert_eq!(recorded.len(), 2);
    }
}

#[test]
fn client_finds_ipc_env_by_platform_rules() {
    run_with_server(env_map(&[]), |envs| {
        let lowercase: Vec<(OsString, OsString)> =
            envs.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.clone())).collect();
        let client = Client::from_envs(lowercase.iter().map(|(k, v)| (k, v))).expect("connect");
        assert_eq!(client.is_some(), cfg!(windows));
    })
    .expect("driver returned error");
}
