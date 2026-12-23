//! The Hub's client where there are no sockets (WebAssembly): nothing can make one, so code that
//! holds an `Option<HttpStore>` compiles, and always finds None.

use crate::Result;
pub use crate::encode_component;

pub enum HttpStore {}

impl HttpStore {
    pub fn base(&self) -> &str {
        match *self {}
    }

    pub async fn approval_link(&self, _env: &str, _id: &str) -> Result<String> {
        match *self {}
    }
}
