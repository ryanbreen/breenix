//! JSON as RFC 8259 and ECMA-404 define it: a value, a reader, a writer, and `json!`.
//!
//! An object's names are in order of their bytes, so equal values have equal text. A 64-bit
//! integer is exact, and one that does not fit is an error, not a rounded number.
//!
//! The reader began as the one of Wonderland's test cases (`bu-case`).
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod convert;
mod read;
mod write;

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;
use core::ops;

pub use convert::{FromJson, ToJson};
pub use read::{from_slice, from_str};
pub use write::{to_string, to_string_pretty};

/// The members of an object.
pub type Map<K = String, V = Value> = BTreeMap<K, V>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<Value>),
    Object(Map),
}

/// A number, in the form its text had: an integer, or one with a fraction or an exponent.
/// 1 and 1.0 are not equal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Number(N);

#[derive(Clone, Copy, Debug, PartialEq)]
enum N {
    Natural(u64),
    /// Always below zero.
    Negative(i64),
    /// Never infinite and never NaN.
    Float(f64),
}

// Without a NaN, each number is equal to itself.
impl Eq for Number {}

impl Number {
    /// The number, unless it is infinite or a NaN, which JSON cannot say.
    pub fn from_f64(value: f64) -> Option<Self> {
        value.is_finite().then_some(Self(N::Float(value)))
    }

    pub fn as_u64(self) -> Option<u64> {
        match self.0 {
            N::Natural(n) => Some(n),
            _ => None,
        }
    }

    pub fn as_i64(self) -> Option<i64> {
        match self.0 {
            N::Natural(n) => n.try_into().ok(),
            N::Negative(n) => Some(n),
            N::Float(_) => None,
        }
    }

    pub fn as_f64(self) -> f64 {
        match self.0 {
            N::Natural(n) => n as f64,
            N::Negative(n) => n as f64,
            N::Float(n) => n,
        }
    }
}

impl From<u64> for Number {
    fn from(n: u64) -> Self {
        Self(N::Natural(n))
    }
}

impl From<i64> for Number {
    fn from(n: i64) -> Self {
        Self(u64::try_from(n).map_or(N::Negative(n), N::Natural))
    }
}

/// What is wrong with a text, and where, or with a value that is not of the wanted type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error(String);

impl Error {
    pub fn new(message: impl fmt::Display) -> Self {
        Self(message.to_string())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl core::error::Error for Error {}

static NULL: Value = Value::Null;

/// What finds a value in another: a member's name, or an item's index.
pub trait Key {
    fn look_in<'v>(&self, value: &'v Value) -> Option<&'v Value>;
    fn find_mut<'v>(&self, value: &'v mut Value) -> Option<&'v mut Value>;
    /// The place for a value, made if there is none.
    fn place<'v>(&self, value: &'v mut Value) -> &'v mut Value;
}

impl Key for str {
    fn look_in<'v>(&self, value: &'v Value) -> Option<&'v Value> {
        value.as_object()?.get(self)
    }

    fn find_mut<'v>(&self, value: &'v mut Value) -> Option<&'v mut Value> {
        value.as_object_mut()?.get_mut(self)
    }

    fn place<'v>(&self, value: &'v mut Value) -> &'v mut Value {
        if value.is_null() {
            *value = Value::Object(Map::new());
        }
        match value {
            Value::Object(members) => members.entry(self.into()).or_default(),
            other => panic!("no member {self:?} in {other}"),
        }
    }
}

impl Key for String {
    fn look_in<'v>(&self, value: &'v Value) -> Option<&'v Value> {
        self.as_str().look_in(value)
    }

    fn find_mut<'v>(&self, value: &'v mut Value) -> Option<&'v mut Value> {
        self.as_str().find_mut(value)
    }

    fn place<'v>(&self, value: &'v mut Value) -> &'v mut Value {
        self.as_str().place(value)
    }
}

impl Key for usize {
    fn look_in<'v>(&self, value: &'v Value) -> Option<&'v Value> {
        value.as_array()?.get(*self)
    }

    fn find_mut<'v>(&self, value: &'v mut Value) -> Option<&'v mut Value> {
        value.as_array_mut()?.get_mut(*self)
    }

    fn place<'v>(&self, value: &'v mut Value) -> &'v mut Value {
        self.find_mut(value).unwrap_or_else(|| panic!("no item {self}"))
    }
}

impl<K: Key + ?Sized> Key for &K {
    fn look_in<'v>(&self, value: &'v Value) -> Option<&'v Value> {
        (**self).look_in(value)
    }

    fn find_mut<'v>(&self, value: &'v mut Value) -> Option<&'v mut Value> {
        (**self).find_mut(value)
    }

    fn place<'v>(&self, value: &'v mut Value) -> &'v mut Value {
        (**self).place(value)
    }
}

/// The member or the item, or null if there is none.
impl<K: Key> ops::Index<K> for Value {
    type Output = Value;

    fn index(&self, key: K) -> &Value {
        key.look_in(self).unwrap_or(&NULL)
    }
}

/// The member, which is made if there is none, or the item, which must be there.
impl<K: Key> ops::IndexMut<K> for Value {
    fn index_mut(&mut self, key: K) -> &mut Value {
        key.place(self)
    }
}

macro_rules! views {
    ($($is:ident $as:ident $as_mut:ident $variant:ident $type:ty;)*) => {$(
        pub fn $is(&self) -> bool {
            matches!(self, Self::$variant(_))
        }

        pub fn $as(&self) -> Option<&$type> {
            match self {
                Self::$variant(value) => Some(value),
                _ => None,
            }
        }

        pub fn $as_mut(&mut self) -> Option<&mut $type> {
            match self {
                Self::$variant(value) => Some(value),
                _ => None,
            }
        }
    )*};
}

impl Value {
    pub fn get(&self, key: impl Key) -> Option<&Value> {
        key.look_in(self)
    }

    pub fn get_mut(&mut self, key: impl Key) -> Option<&mut Value> {
        key.find_mut(self)
    }

    views! {
        is_array as_array as_array_mut Array Vec<Value>;
        is_object as_object as_object_mut Object Map;
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    pub fn is_string(&self) -> bool {
        matches!(self, Self::String(_))
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text),
            _ => None,
        }
    }

    fn number(&self) -> Option<Number> {
        match self {
            Self::Number(number) => Some(*number),
            _ => None,
        }
    }

    /// The integer, if that is what the number is.
    pub fn as_u64(&self) -> Option<u64> {
        self.number()?.as_u64()
    }

    pub fn as_i64(&self) -> Option<i64> {
        self.number()?.as_i64()
    }

    /// Any number.
    pub fn as_f64(&self) -> Option<f64> {
        Some(self.number()?.as_f64())
    }
}

/// A value from its JSON: `json!({"name": name, "at": [1, 2.5, null], (key): value})`.
///
/// What is not JSON is an expression, which is borrowed and can be of any type that has
/// `ToJson`. A name is a literal, a variable, or an expression in parentheses, and becomes a
/// `String`.
#[macro_export]
macro_rules! json {
    // The members that are left for the map $m.
    (@members $m:ident) => {};
    (@members $m:ident $name:tt : null $(, $($rest:tt)*)?) => {
        $crate::json!(@member $m $name $crate::Value::Null);
        $crate::json!(@members $m $($($rest)*)?);
    };
    (@members $m:ident $name:tt : [$($items:tt)*] $(, $($rest:tt)*)?) => {
        $crate::json!(@member $m $name $crate::json!([$($items)*]));
        $crate::json!(@members $m $($($rest)*)?);
    };
    (@members $m:ident $name:tt : {$($members:tt)*} $(, $($rest:tt)*)?) => {
        $crate::json!(@member $m $name $crate::json!({$($members)*}));
        $crate::json!(@members $m $($($rest)*)?);
    };
    (@members $m:ident $name:tt : $value:expr $(, $($rest:tt)*)?) => {
        $crate::json!(@member $m $name $crate::ToJson::to_json(&$value));
        $crate::json!(@members $m $($($rest)*)?);
    };
    (@member $m:ident $name:tt $value:expr) => {
        $m.insert(::core::convert::Into::into($name), $value);
    };

    // The items that are left for the array $a.
    (@items $a:ident) => {};
    (@items $a:ident null $(, $($rest:tt)*)?) => {
        $a.push($crate::Value::Null);
        $crate::json!(@items $a $($($rest)*)?);
    };
    (@items $a:ident [$($items:tt)*] $(, $($rest:tt)*)?) => {
        $a.push($crate::json!([$($items)*]));
        $crate::json!(@items $a $($($rest)*)?);
    };
    (@items $a:ident {$($members:tt)*} $(, $($rest:tt)*)?) => {
        $a.push($crate::json!({$($members)*}));
        $crate::json!(@items $a $($($rest)*)?);
    };
    (@items $a:ident $value:expr $(, $($rest:tt)*)?) => {
        $a.push($crate::ToJson::to_json(&$value));
        $crate::json!(@items $a $($($rest)*)?);
    };

    (null) => { $crate::Value::Null };
    ([]) => { $crate::Value::Array(::core::default::Default::default()) };
    ([$($items:tt)+]) => {{
        let mut items = $crate::Items::default();
        $crate::json!(@items items $($items)+);
        $crate::Value::Array(items)
    }};
    ({}) => { $crate::Value::Object(<$crate::Map>::new()) };
    ({$($members:tt)+}) => {{
        let mut members = <$crate::Map>::new();
        $crate::json!(@members members $($members)+);
        $crate::Value::Object(members)
    }};
    ($value:expr) => { $crate::ToJson::to_json(&$value) };
}

/// The items of an array, by a name that `json!` can use in any crate.
#[doc(hidden)]
pub type Items = Vec<Value>;
