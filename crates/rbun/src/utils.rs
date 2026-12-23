//! Small helpers: [`ResultExt`] to throw Rust errors, and [`format_error`].

use core::hash::{BuildHasherDefault, Hasher};
use std::fmt::Write as _;
use std::path::Path;

use crate::ctx::Ctx;
use crate::error::{CaughtError, Error, ErrorKind, Exception, Result};

/// Turn an error, or a missing value, into a pending JavaScript exception.
pub trait ResultExt<T> {
    /// Throw an `Error` with the message `msg: cause`.
    fn or_throw_msg(self, ctx: &Ctx<'_>, msg: &str) -> Result<T>;
    /// Throw an `Error`.
    fn or_throw(self, ctx: &Ctx<'_>) -> Result<T>;
    /// Throw a `RangeError`, with the message `msg: cause` if there is one.
    fn or_throw_range(self, ctx: &Ctx<'_>, msg: Option<&str>) -> Result<T>;
    /// Throw a `TypeError`, with the message `msg: cause` if there is one.
    fn or_throw_type(self, ctx: &Ctx<'_>, msg: Option<&str>) -> Result<T>;
}

fn throw(ctx: &Ctx<'_>, kind: ErrorKind, msg: Option<&str>, cause: &dyn core::fmt::Display) -> Error {
    let message = match msg {
        Some(msg) => format!("{msg}: {cause}"),
        None => cause.to_string(),
    };
    Exception::throw_kind(ctx, kind, &message)
}

impl<T, E: core::fmt::Display> ResultExt<T> for core::result::Result<T, E> {
    fn or_throw_msg(self, ctx: &Ctx<'_>, msg: &str) -> Result<T> {
        self.map_err(|cause| throw(ctx, ErrorKind::Error, Some(msg), &cause))
    }
    fn or_throw(self, ctx: &Ctx<'_>) -> Result<T> {
        self.map_err(|cause| throw(ctx, ErrorKind::Error, None, &cause))
    }
    fn or_throw_range(self, ctx: &Ctx<'_>, msg: Option<&str>) -> Result<T> {
        self.map_err(|cause| throw(ctx, ErrorKind::Range, msg, &cause))
    }
    fn or_throw_type(self, ctx: &Ctx<'_>, msg: Option<&str>) -> Result<T> {
        self.map_err(|cause| throw(ctx, ErrorKind::Type, msg, &cause))
    }
}

const NO_VALUE: &str = "value was None";

impl<T> ResultExt<T> for Option<T> {
    fn or_throw_msg(self, ctx: &Ctx<'_>, msg: &str) -> Result<T> {
        self.ok_or_else(|| throw(ctx, ErrorKind::Error, None, &msg))
    }
    fn or_throw(self, ctx: &Ctx<'_>) -> Result<T> {
        self.ok_or_else(|| throw(ctx, ErrorKind::Error, None, &NO_VALUE))
    }
    fn or_throw_range(self, ctx: &Ctx<'_>, msg: Option<&str>) -> Result<T> {
        self.ok_or_else(|| throw(ctx, ErrorKind::Range, None, &msg.unwrap_or(NO_VALUE)))
    }
    fn or_throw_type(self, ctx: &Ctx<'_>, msg: Option<&str>) -> Result<T> {
        self.ok_or_else(|| throw(ctx, ErrorKind::Type, None, &msg.unwrap_or(NO_VALUE)))
    }
}

/// An [`Error`] as text for a log. For an exception, that is its message and
/// stack, and it is no longer pending afterwards.
pub fn format_error(ctx: &Ctx<'_>, error: Error) -> String {
    match CaughtError::from_error(ctx, error) {
        CaughtError::Error(error) => error.to_string(),
        CaughtError::Exception(exception) => exception.to_string(),
        CaughtError::Value(value) => {
            let json = ctx.quietly(|| value.to_json()).flatten();
            format!("JavaScript threw a value that is not an Error: {}", json.unwrap_or_else(|| value.to_string_lossy()))
        }
    }
}

/// The `file://` URL of an absolute path.
pub(crate) fn file_url(path: &Path) -> String {
    let path = path.as_os_str().as_encoded_bytes();
    let mut url = String::with_capacity("file://".len() + path.len());
    url.push_str("file://");
    for &byte in path {
        // What would end the path, start an escape, or be escaped by a parser.
        if byte <= b' ' || byte >= 0x7f || b"%?#\"<>`{}\\^|".contains(&byte) {
            let _ = write!(url, "%{byte:02X}");
        } else {
            url.push(byte as char);
        }
    }
    url
}

/// The multiplicative hash of the Rust compiler, for keys that no attacker can
/// use to slow a table down: the caches have a fixed size, and types and names of
/// modules come from the program.
#[derive(Default)]
pub(crate) struct FxHasher(u64);

pub(crate) type FastHasher = BuildHasherDefault<FxHasher>;

impl FxHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for word in words {
            self.add(u64::from_le_bytes(*word));
        }
        // Overlapping reads take less than a copy of unknown length.
        if let (Some(start), Some(end)) = (rest.first_chunk::<4>(), rest.last_chunk::<4>()) {
            self.add(u64::from(u32::from_le_bytes(*start)) | u64::from(u32::from_le_bytes(*end)) << 32);
        } else if let (Some(&first), Some(&last)) = (rest.first(), rest.last()) {
            self.add(u64::from(first) | u64::from(rest[rest.len() / 2]) << 8 | u64::from(last) << 16);
        }
    }
    #[inline]
    fn write_u8(&mut self, n: u8) {
        self.add(u64::from(n));
    }
    #[inline]
    fn write_u64(&mut self, n: u64) {
        self.add(n);
    }
    #[inline]
    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }
    #[inline]
    fn finish(&self) -> u64 {
        // The table takes its index from the low bits, where the product mixes least.
        self.0.rotate_left(26)
    }
}

#[cfg(test)]
mod tests {
    use super::file_url;
    use std::path::Path;

    #[test]
    fn file_urls_are_escaped() {
        assert_eq!(file_url(Path::new("/a/[rbun-eval].js")), "file:///a/[rbun-eval].js");
        assert_eq!(file_url(Path::new("/a b/50%#1?.js")), "file:///a%20b/50%25%231%3F.js");
        assert_eq!(file_url(Path::new("/é.js")), "file:///%C3%A9.js");
    }
}
