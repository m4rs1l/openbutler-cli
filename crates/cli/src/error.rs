//! The one failure type every command returns.

/// A command failure: the message printed to stderr and the exit class.
#[derive(Debug, thiserror::Error)]
pub enum CliError {
    /// The daemon did not answer (not running, wrong data dir, or a wire
    /// fault on the way).
    #[error("{0}")]
    Client(#[from] openbutler_client::ClientError),
    /// The daemon refused or the payload did not fit its contract.
    #[error("{0}")]
    Answer(String),
    /// The payload did not decode into the contract type.
    #[error("{action} payload does not match the wire contract: {source}")]
    Decode {
        action: &'static str,
        #[source]
        source: serde_json::Error,
    },
    /// A run stopped before it produced anything (the two source
    /// deadline sentences, verbatim).
    #[error("{0}")]
    Run(String),
    /// The host stayed on the endpoint past the stop window; this build
    /// keeps no pid record, so its identity can never be verified and
    /// it is never terminated blindly (source refusal, verbatim).
    #[error("{0}")]
    Stop(String),
    /// The host could not be spawned or died during boot (diagnosed
    /// from the machine log's own words, source-style).
    #[error("{0}")]
    Start(String),
    /// The stored backend cannot be used (the message names the file and the
    /// remedy).
    #[error("{0}")]
    Backend(String),
}
