mod cli;
mod collections;
mod napi_client;
pub mod session;

// Public exports for vt_bin
pub use cli::{CacheSubcommand, Command, RunCommand, RunFlags};
pub use session::{
    CommandHandler, ExitStatus, HandledCommand, PlanFromCliError, Session, SessionConfig,
    print_error,
};
pub use vt_graph::{
    config::{
        self,
        user::{EnabledCacheConfig, UserCacheConfig, UserTaskConfig, UserTaskOptions},
    },
    loader,
};
/// TLS settings of the remote cache client, for
/// [`SessionConfig::remote_cache_tls`].
pub mod remote_cache {
    pub use vt_remote_cache::{Certificate, TlsConfig, TlsRoots};
}
/// Re-exports useful for `CommandHandler` implementations.
pub use vt_plan::get_path_env;
pub use vt_plan::{MARKER_ENV_NAME, plan_request, plan_request::ScriptCommand};
