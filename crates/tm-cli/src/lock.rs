//! The Agent's collector lock (upstream `claimCollector('agent')`), shared
//! with the app through `tm_collector::collector_lock`.

use crate::config::{Env, shared_data_dir};

/// `claimCollector('agent')`: in the default data directory and the
/// configured one (when `TOKEN_MONITOR_SHARED_DIR` points elsewhere).
pub fn claim_collector(env: &Env) -> anyhow::Result<()> {
    let mut default_env = env.clone();
    default_env.remove("TOKEN_MONITOR_SHARED_DIR");
    let dirs = [shared_data_dir(&default_env), shared_data_dir(env)];
    tm_collector::collector_lock::claim(tm_collector::collector_lock::Role::Agent, &dirs).map_err(anyhow::Error::new)
}
