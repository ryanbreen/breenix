//! Between JSON and Rust's types.

use alloc::borrow::{Cow, ToOwned};
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::{Error, Map, Number, Value};

/// What `json!` can put in a value.
pub trait ToJson {
    fn to_json(&self) -> Value;
}

/// What a value can be read as.
pub trait FromJson: Sized {
    fn from_json(value: Value) -> Result<Self, Error>;

    /// What a member that is not in its object is read as.
    fn absent() -> Option<Self> {
        None
    }
}

impl Value {
    /// Take the member `name` out of an object, as a `T`. An error says the name.
    pub fn take<T: FromJson>(&mut self, name: &str) -> Result<T, Error> {
        match self.as_object_mut().and_then(|members| members.remove(name)) {
            Some(value) => T::from_json(value).map_err(|error| Error(format!("{name}: {error}"))),
            None => T::absent().ok_or_else(|| Error(format!("no {name}"))),
        }
    }
}

fn wanted<T>(what: &str, value: &Value) -> Result<T, Error> {
    let found = match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    };
    Err(Error(format!("expected {what}, not {found}")))
}

macro_rules! integers {
    ($wide:ident $as:ident: $($type:ty)*) => {$(
        impl From<$type> for Value {
            fn from(n: $type) -> Self {
                Self::Number(Number::from(n as $wide))
            }
        }

        impl ToJson for $type {
            fn to_json(&self) -> Value {
                (*self).into()
            }
        }

        impl FromJson for $type {
            fn from_json(value: Value) -> Result<Self, Error> {
                match value.$as().map(Self::try_from) {
                    Some(Ok(n)) => Ok(n),
                    _ if matches!(value, Value::Number(_)) => {
                        Err(Error(format!("{value} is not a {}", stringify!($type))))
                    }
                    _ => wanted("a number", &value),
                }
            }
        }

        impl PartialEq<$type> for Value {
            fn eq(&self, other: &$type) -> bool {
                self.$as() == Some(*other as $wide)
            }
        }
    )*};
}

integers!(u64 as_u64: u8 u16 u32 u64 usize);
integers!(i64 as_i64: i8 i16 i32 i64 isize);

impl From<f64> for Value {
    /// Null for a number that JSON cannot say: an infinite one, or a NaN.
    fn from(n: f64) -> Self {
        Number::from_f64(n).map_or(Self::Null, Self::Number)
    }
}

impl From<f32> for Value {
    fn from(n: f32) -> Self {
        f64::from(n).into()
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<&str> for Value {
    fn from(text: &str) -> Self {
        Self::String(text.into())
    }
}

impl From<String> for Value {
    fn from(text: String) -> Self {
        Self::String(text)
    }
}

impl From<Map> for Value {
    fn from(members: Map) -> Self {
        Self::Object(members)
    }
}

impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(items: Vec<T>) -> Self {
        items.into_iter().collect()
    }
}

impl<T: Into<Value>> FromIterator<T> for Value {
    fn from_iter<I: IntoIterator<Item = T>>(items: I) -> Self {
        Self::Array(items.into_iter().map(Into::into).collect())
    }
}

macro_rules! copied {
    ($($type:ty)*) => {$(
        impl ToJson for $type {
            fn to_json(&self) -> Value {
                (*self).into()
            }
        }
    )*};
}

copied!(f32 f64 bool);

impl ToJson for Value {
    fn to_json(&self) -> Value {
        self.clone()
    }
}

impl ToJson for str {
    fn to_json(&self) -> Value {
        self.into()
    }
}

impl ToJson for String {
    fn to_json(&self) -> Value {
        self.as_str().into()
    }
}

impl<T: ToJson + ToOwned + ?Sized> ToJson for Cow<'_, T> {
    fn to_json(&self) -> Value {
        (**self).to_json()
    }
}

impl<T: ToJson + ?Sized> ToJson for &T {
    fn to_json(&self) -> Value {
        (**self).to_json()
    }
}

impl<T: ToJson + ?Sized> ToJson for Box<T> {
    fn to_json(&self) -> Value {
        (**self).to_json()
    }
}

impl<T: ToJson> ToJson for Option<T> {
    fn to_json(&self) -> Value {
        self.as_ref().map_or(Value::Null, T::to_json)
    }
}

impl<T: ToJson> ToJson for [T] {
    fn to_json(&self) -> Value {
        self.iter().map(T::to_json).collect()
    }
}

impl<T: ToJson, const N: usize> ToJson for [T; N] {
    fn to_json(&self) -> Value {
        self.as_slice().to_json()
    }
}

impl<T: ToJson> ToJson for Vec<T> {
    fn to_json(&self) -> Value {
        self.as_slice().to_json()
    }
}

impl<T: ToJson> ToJson for BTreeSet<T> {
    fn to_json(&self) -> Value {
        self.iter().map(T::to_json).collect()
    }
}

/// An object, whose names are the keys as they are printed.
impl<K: ToString, V: ToJson> ToJson for BTreeMap<K, V> {
    fn to_json(&self) -> Value {
        Value::Object(self.iter().map(|(name, value)| (name.to_string(), value.to_json())).collect())
    }
}

macro_rules! tuples {
    ($($($name:ident)+;)*) => {$(
        /// An array, with an item for each.
        impl<$($name: ToJson),+> ToJson for ($($name,)+) {
            fn to_json(&self) -> Value {
                #[allow(non_snake_case)]
                let ($($name,)+) = self;
                Value::Array(Vec::from([$($name.to_json()),+]))
            }
        }
    )*};
}

tuples! {
    A B;
    A B C;
    A B C D;
}

impl FromJson for Value {
    fn from_json(value: Value) -> Result<Self, Error> {
        Ok(value)
    }
}

impl FromJson for bool {
    fn from_json(value: Value) -> Result<Self, Error> {
        value.as_bool().map_or_else(|| wanted("a boolean", &value), Ok)
    }
}

impl FromJson for String {
    fn from_json(value: Value) -> Result<Self, Error> {
        match value {
            Value::String(text) => Ok(text),
            other => wanted("a string", &other),
        }
    }
}

/// `None` for null, and for a member that is not there.
impl<T: FromJson> FromJson for Option<T> {
    fn from_json(value: Value) -> Result<Self, Error> {
        if value.is_null() { Ok(None) } else { T::from_json(value).map(Some) }
    }

    fn absent() -> Option<Self> {
        Some(None)
    }
}

impl<T: FromJson> FromJson for Vec<T> {
    fn from_json(value: Value) -> Result<Self, Error> {
        match value {
            Value::Array(items) => items.into_iter().map(T::from_json).collect(),
            other => wanted("an array", &other),
        }
    }
}

impl<T: FromJson, const N: usize> FromJson for [T; N] {
    fn from_json(value: Value) -> Result<Self, Error> {
        let items = Vec::from_json(value)?;
        let count = items.len();
        items.try_into().map_err(|_| Error(format!("expected {N} items, not {count}")))
    }
}

impl<T: FromJson> FromJson for BTreeMap<String, T> {
    fn from_json(value: Value) -> Result<Self, Error> {
        match value {
            Value::Object(members) => members
                .into_iter()
                .map(|(name, value)| match T::from_json(value) {
                    Ok(value) => Ok((name, value)),
                    Err(error) => Err(Error(format!("{name}: {error}"))),
                })
                .collect(),
            other => wanted("an object", &other),
        }
    }
}

impl PartialEq<str> for Value {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == Some(other)
    }
}

impl PartialEq<&str> for Value {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == Some(other)
    }
}

impl PartialEq<String> for Value {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == Some(other)
    }
}

impl PartialEq<bool> for Value {
    fn eq(&self, other: &bool) -> bool {
        self.as_bool() == Some(*other)
    }
}

impl PartialEq<f64> for Value {
    fn eq(&self, other: &f64) -> bool {
        self.as_f64() == Some(*other)
    }
}
