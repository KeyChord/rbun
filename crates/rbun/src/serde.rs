//! Convert between JavaScript values and types that implement serde's traits.
//!
//! This goes through JSON. So `undefined`, functions and symbols in an object are
//! left out, as `JSON.stringify` does, and a `u64` above 2^53 loses precision.

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::ctx::Ctx;
use crate::error::{Error, Result};
use crate::value::Value;

pub fn to_value<'js, T: Serialize>(ctx: Ctx<'js>, value: T) -> Result<Value<'js>> {
    ctx.json_parse(serde_json::to_vec(&value)?)
}

/// `undefined` converts to what `null` does.
pub fn from_value<'js, T: DeserializeOwned>(value: Value<'js>) -> Result<T> {
    match value.to_json()? {
        Some(json) => Ok(serde_json::from_str(&json)?),
        None if value.is_undefined() => {
            T::deserialize(serde_json::Value::Null).map_err(|_| Error::new_from_js("undefined", core::any::type_name::<T>()))
        }
        None => Err(Error::new_from_js(value.type_name(), core::any::type_name::<T>())),
    }
}
