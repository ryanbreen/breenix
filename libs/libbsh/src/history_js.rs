//! The shell's one history list, shared by the line editor and the
//! JavaScript global `history`:
//!
//! - `history.length`: the number of entries;
//! - `history.get(i)`: entry `i`, oldest first; a negative `i` counts back from
//!   the newest, and an index out of range gives `undefined`;
//! - `history.entries()`: an array of the entries, oldest first;
//! - `history.search(text)`: the entries containing `text`, newest first;
//! - `history.clear()`: empty the list and the history file.
//!
//! A line that is running does not see itself, so `history.get(-1)` is the
//! command entered before it. JavaScript strings are UTF-8: a byte of an
//! entry that is not part of valid UTF-8 becomes the character U+E000 plus
//! that byte, one character per byte (not U+FFFD).

use crate::history::History;
use breenish_js::error::{JsError, JsResult};
use breenish_js::object::{JsObject, ObjectHeap};
use breenish_js::string::StringPool;
use breenish_js::value::JsValue;
use breenish_js::{Context, NativeFn};
use std::cell::RefCell;

thread_local! {
    static HISTORY: RefCell<History> = RefCell::new(History::new());
}

/// Run `f` on the shell's history list.
pub fn with<R>(f: impl FnOnce(&mut History) -> R) -> R {
    HISTORY.with(|history| f(&mut history.borrow_mut()))
}

/// Add the global `history` object to `ctx`.
pub fn register(ctx: &mut Context) {
    ctx.register_native_object_with_getters(
        "history",
        &[
            ("get", get as NativeFn),
            ("entries", entries as NativeFn),
            ("search", search as NativeFn),
            ("clear", clear as NativeFn),
        ],
        &[("length", length as NativeFn)],
    );
}

/// An entry as a JavaScript string.
pub fn to_js(entry: &[u8]) -> String {
    let mut text = String::with_capacity(entry.len());
    for chunk in entry.utf8_chunks() {
        text.push_str(chunk.valid());
        for &byte in chunk.invalid() {
            // Each of U+E000 to U+E0FF is a char, so this adds exactly one.
            text.extend(char::from_u32(0xE000 + u32::from(byte)));
        }
    }
    text
}

fn string(text: &str, strings: &mut StringPool) -> JsValue {
    JsValue::string(strings.intern(text))
}

fn array(items: Vec<JsValue>, heap: &mut ObjectHeap) -> JsValue {
    let mut array = JsObject::new_array();
    for item in items {
        array.push(item);
    }
    JsValue::object(heap.alloc(array))
}

fn length(_args: &[JsValue], _strings: &mut StringPool, _heap: &mut ObjectHeap) -> JsResult<JsValue> {
    Ok(JsValue::number(with(|h| h.earlier().len()) as f64))
}

fn get(args: &[JsValue], strings: &mut StringPool, _heap: &mut ObjectHeap) -> JsResult<JsValue> {
    let index = args.first().map_or(f64::NAN, |v| v.to_number());
    let entry = with(|h| {
        let entries = h.earlier();
        let len = entries.len() as f64;
        let at = if index < 0.0 { len + index } else { index };
        // NaN and fractions fail the first test; out-of-range indexes the second.
        (at.fract() == 0.0 && (0.0..len).contains(&at)).then(|| to_js(&entries[at as usize]))
    });
    Ok(entry.map_or(JsValue::undefined(), |text| string(&text, strings)))
}

fn entries(_args: &[JsValue], strings: &mut StringPool, heap: &mut ObjectHeap) -> JsResult<JsValue> {
    let texts: Vec<String> = with(|h| h.earlier().iter().map(|e| to_js(e)).collect());
    let items = texts.iter().map(|text| string(text, strings)).collect();
    Ok(array(items, heap))
}

fn search(args: &[JsValue], strings: &mut StringPool, heap: &mut ObjectHeap) -> JsResult<JsValue> {
    let Some(text) = args.first().filter(|v| v.is_string()) else {
        return Err(JsError::type_error("history.search: text must be a string"));
    };
    let text = strings.get(text.as_string_id()).to_owned();
    let found: Vec<String> = with(|h| {
        h.earlier().iter().rev().map(|e| to_js(e)).filter(|entry| entry.contains(&text)).collect()
    });
    let items = found.iter().map(|entry| string(entry, strings)).collect();
    Ok(array(items, heap))
}

fn clear(_args: &[JsValue], _strings: &mut StringPool, _heap: &mut ObjectHeap) -> JsResult<JsValue> {
    with(History::clear);
    Ok(JsValue::undefined())
}
