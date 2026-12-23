//! The Net effect for WebAssembly, which has no sockets: nothing makes one, so no value
//! holds one.

use crate::value::Value;

/// A socket's origin. There are no sockets here.
pub fn socket_origin(_v: &Value) -> Option<&str> {
    None
}
