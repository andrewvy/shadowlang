//! The CodeStore effect's store service: [StoreHost] behind shadow-server's plug, so a
//! Shadowlang program served by `shadow serve --code-store <dir>` (the Shadowlang Hub) serves
//! stores exactly as Shadow Hub does.

use crate::servers::CameFrom;
use crate::service::{Body, full};
use crate::tenancy::{StoreCaller, StoreHost};
use futures::FutureExt;
use futures::future::BoxFuture;
use shadow_server::codestore::{CodeStoreBucket, CodeStoreBucketRequest, CodeStoreHost, CodeStoreRef, CodeStoreRequest, CodeStoreUsage};
use std::sync::Arc;

/// shadow-server's CodeStore plug, served by a [StoreHost].
pub struct StorePlug(pub Arc<StoreHost>);

/// The headers a request made in memory keeps: its length is its own.
fn kept_header(k: &str) -> bool {
    !matches!(k, "content-length" | "transfer-encoding" | "connection" | "host")
}

impl CodeStoreHost for StorePlug {
    fn create(&self, store: CodeStoreRef) -> BoxFuture<'static, Result<String, String>> {
        let host = self.0.clone();
        async move { host.create(&store).await.map_err(|e| e.message()) }.boxed()
    }

    fn usage(&self, store: CodeStoreRef) -> BoxFuture<'static, Result<CodeStoreUsage, String>> {
        let host = self.0.clone();
        async move {
            let (stored_bytes, own_bucket) = host.usage(&store).await.map_err(|e| e.message())?;
            Ok(CodeStoreUsage { stored_bytes, own_bucket })
        }
        .boxed()
    }

    fn drop_store(&self, store: CodeStoreRef) -> BoxFuture<'static, Result<i64, String>> {
        let host = self.0.clone();
        async move { host.drop_store(&store).await.map(|n| n as i64).map_err(|e| e.message()) }.boxed()
    }

    fn bucket(&self, r: CodeStoreBucketRequest) -> BoxFuture<'static, Result<CodeStoreBucket, hyper::Response<Body>>> {
        let host = self.0.clone();
        async move { host.bucket(r).await }.boxed()
    }

    fn serve(&self, r: CodeStoreRequest) -> BoxFuture<'static, hyper::Response<Body>> {
        let host = self.0.clone();
        async move {
            let mut b = hyper::Request::builder().method(r.method.as_str()).uri(&r.path);
            for (k, v) in r.headers.iter().filter(|(k, _)| kept_header(k)) {
                b = b.header(k.as_str(), v.as_str());
            }
            b = b.header("content-length", r.body.len().to_string());
            if let Ok(ip) = r.client_ip.parse() {
                b = b.extension(CameFrom(ip));
            }
            let req = match b.body(full(r.body)) {
                Ok(req) => req,
                Err(e) => return crate::service::fail(&shadow_core::error::ShadowError::simple("usage", format!("bad request: {e}"))),
            };
            let caller = r.caller.map(|c| StoreCaller { principal: c.principal, scopes: c.scopes, envs: c.envs, by: c.by, token: c.token });
            let sub = r.path.split('?').next().unwrap_or_default().to_string();
            host.serve(req, r.store.as_ref(), &sub, caller).await
        }
        .boxed()
    }
}
