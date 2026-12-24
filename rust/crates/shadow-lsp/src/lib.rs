//! The language server: LSP over stdio, backed by
//! the store, not by files.
//!
//! Every answer comes from the hash graph, so go-to-definition and
//! find-references are exact and never stale. Definitions open as virtual
//! documents (shadow://main/notes/add.shd) that render the stored definition
//! with today's names. Workbench files on disk (*.shd with //@ markers) and
//! virtual documents share one save path: changed definitions become one
//! hash-guarded patch.
//!
//! The JSON-RPC framing (Content-Length headers) is written out by hand.

pub mod control;
pub mod doc;
mod format;
pub mod names;
pub mod navx;
pub mod server;
pub mod sites;
pub mod uri;
pub mod util;

pub use server::Server;
pub use uri::{ShadowUri, def_uri, ns_def_uri, parse_shadow_uri, version_uri};

use shadow_deploy::env::Environments;
use shadow_store::ObjectStore;
use shadow_store::http::HttpStore;
use std::path::PathBuf;
use std::sync::Arc;

/// What the server needs from an opened workspace (the CLI's `Workspace`, field for field).
pub struct LspWorkspace {
    pub root: PathBuf,
    pub store: Arc<dyn ObjectStore>,
    /// The Hub, when the store is one (for approval links).
    pub hub: Option<Arc<HttpStore>>,
    pub envs: Environments,
    pub identity: String,
}

/// Serve the language server over any byte stream until the client sends `exit` or the input ends.
/// `notice` is shown to the person once the editor has connected (e.g. "created an empty store").
pub async fn run<I, O>(ws: LspWorkspace, notice: Option<String>, input: I, output: O) -> std::io::Result<()>
where
    I: tokio::io::AsyncRead + Unpin + Send + 'static,
    O: tokio::io::AsyncWrite + Unpin,
{
    let mut server = Server::new(ws);
    server.notice = notice;
    server::serve(&mut server, input, output).await
}

#[cfg(not(target_family = "wasm"))]
/// `shadow lsp`: the language server on stdin and stdout.
pub async fn run_stdio(ws: LspWorkspace, notice: Option<String>) -> std::io::Result<()> {
    run(ws, notice, tokio::io::stdin(), tokio::io::stdout()).await
}
