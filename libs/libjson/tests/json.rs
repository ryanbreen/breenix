//! What the library promises: only the grammar is read, a text comes back as it was, and an
//! error says where.

use libjson::{from_slice, from_str, json, to_string, to_string_pretty, Map, Value};

fn read(text: &str) -> Value {
    from_str(text).unwrap()
}

#[test]
fn values_come_back_from_their_text() {
    let text = r#" {"z":[1,-0.50e+3,true,null],"a":"\u00e9\ud83d\ude00\"\\\/\b\f\n\r\t\u0001é","":{}} "#;
    let written = read(text).to_string();
    assert_eq!(written, r#"{"":{},"a":"é😀\"\\/\b\f\n\r\t\u0001é","z":[1,-500.0,true,null]}"#);
    assert_eq!(read(&written), read(text));
}

#[test]
fn only_the_grammar_is_read() {
    for bad in [
        "", " ", "[1] 2", "[1,]", "[,1]", "[1 2]", "{\"a\":1,}", "{\"a\" 1}", "{a:1}", "{1:1}",
        "{\"a\":1,\"\\u0061\":2}", "[", "{", "nul", "True", "01", "-", "-01", "+1", ".5", "1.", "1e",
        "1e+", "0x1", "NaN", "\"a", "\"\n\"", "\"\t\"", "'a'", r#""\x""#, r#""\u12g4""#, r#""\u123"#,
        r#""\ud800""#, r#""\udc00""#, r#""\ud800\u0041""#, r#""\ud800\ud800""#, r#""\ud800x""#,
        "\u{feff}1", "\u{a0}1", "1\0",
    ] {
        assert!(from_str::<Value>(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn depth_has_a_limit() {
    let nested = |depth: usize| "[".repeat(depth) + "0" + &"]".repeat(depth);
    assert_eq!(read(&nested(128)).to_string(), nested(128));
    assert!(from_str::<Value>(&nested(129)).is_err());
    assert!(from_str::<Value>(&"[{\"a\":".repeat(1_000_000)).is_err());
}

#[test]
fn an_error_has_its_place() {
    for (text, place) in [
        ("{\"é\": 1,\n \"é\": tru}", "line 2, column 2: "),
        ("[\n\n  \"é\\q\"]", "line 3, column 5: "),
        ("[1", "line 1, column 3: "),
        ("[1, 18446744073709551616]", "line 1, column 5: "),
    ] {
        let error = from_str::<Value>(text).unwrap_err().to_string();
        assert!(error.starts_with(place), "{error}");
    }
    let error = from_slice::<Value>(b"[\n\"\xc3\xa9\xff\"]").unwrap_err().to_string();
    assert!(error.starts_with("line 2, column 3: "), "{error}");
}

#[test]
fn integers_are_exact_and_other_numbers_come_back() {
    for text in ["0", "18446744073709551615", "-9223372036854775808", "9007199254740993", "-1"] {
        assert_eq!(read(text).to_string(), text);
    }
    assert_eq!(read("18446744073709551615").as_u64(), Some(u64::MAX));
    assert_eq!(read("-9223372036854775808").as_i64(), Some(i64::MIN));
    assert_eq!(read("9223372036854775808").as_i64(), None);
    for past in ["18446744073709551616", "-9223372036854775809", "1e999"] {
        assert!(from_str::<Value>(past).is_err(), "{past}");
    }
    // An integer and a float are not the same value, and both are numbers.
    assert_ne!(read("1"), read("1.0"));
    assert_eq!((read("1.0").as_u64(), read("1.0").as_f64(), read("1").as_f64()), (None, Some(1.0), Some(1.0)));
    for (float, text) in [
        (0.0, "0.0"), (-0.0, "-0.0"), (1.0, "1.0"), (0.1, "0.1"), (1.5e300, "1.5e+300"), (1e15, "1000000000000000.0"),
        (1e16, "1e+16"), (0.00001, "0.00001"), (0.0000099, "9.9e-6"), (f64::MIN_POSITIVE, "2.2250738585072014e-308"),
        (-123.456, "-123.456"),
    ] {
        assert_eq!(json!(float).to_string(), text);
        assert_eq!(read(text).as_f64(), Some(float));
    }
    assert_eq!(json!([f64::NAN, f64::INFINITY]).to_string(), "[null,null]");
}

#[test]
fn a_value_is_built_from_its_json() {
    let (name, more, none) = (String::from("a\"b"), vec![1u8, 2], None::<u32>);
    let value = json!({
        "name": name, "list": [null, [], {}, more.len() + 1, -3, "x", [true, 2.5]], "none": none, "more": more,
        (format!("{name}!")): {"pair": (1, "two")}, (name.as_str()): if more.is_empty() { 0 } else { 1 },
    });
    assert_eq!(
        value.to_string(),
        r#"{"a\"b":1,"a\"b!":{"pair":[1,"two"]},"list":[null,[],{},3,-3,"x",[true,2.5]],"more":[1,2],"name":"a\"b","none":null}"#
    );
    // Neither was moved.
    assert_eq!((name.len(), more.len()), (3, 2));
    assert_eq!(json!(null), Value::Null);
    assert_eq!(json!(Map::from([("k".to_string(), json!(1))])), json!({"k": 1}));
}

#[test]
fn a_member_that_is_not_there_is_null_until_it_is_given() {
    let mut value = json!({"a": [1, {"b": "c"}]});
    assert_eq!(value["a"][1]["b"], "c");
    assert!(value["a"][9]["x"].is_null() && value["a"]["b"].is_null() && value.get("z").is_none());
    value["n"]["m"] = json!(7);
    value["a"][0] = json!(false);
    assert_eq!(value, json!({"a": [false, {"b": "c"}], "n": {"m": 7}}));
}

#[test]
fn the_long_form_has_a_line_for_each() {
    let value = json!({"b": [1, {"c": []}], "a": {}});
    let long = "{\n  \"a\": {},\n  \"b\": [\n    1,\n    {\n      \"c\": []\n    }\n  ]\n}";
    assert_eq!(to_string_pretty(&value), long);
    assert_eq!(format!("{value:#}"), long);
    assert_eq!(to_string(&value), format!("{value}"));
    assert_eq!(read(long), value);
}

#[test]
fn types_are_read_with_the_place_of_what_is_wrong() {
    assert_eq!(from_str::<[u8; 3]>("[1,2,255]").unwrap(), [1, 2, 255]);
    for (text, error) in [
        ("[1,2]", "expected 3 items, not 2"),
        ("[1,2,256]", "256 is not a u8"),
        ("[1,2,\"3\"]", "expected a number, not a string"),
        ("{}", "expected an array, not an object"),
    ] {
        assert_eq!(from_str::<[u8; 3]>(text).unwrap_err().to_string(), error);
    }
    let mut value = json!({"id": "a", "size": "big", "gone": null});
    assert_eq!(value.take::<String>("id").unwrap(), "a");
    assert_eq!(value.take::<String>("id").unwrap_err().to_string(), "no id");
    assert_eq!(value.take::<u64>("size").unwrap_err().to_string(), "size: expected a number, not a string");
    assert_eq!((value.take::<Option<u64>>("gone").unwrap(), value.take::<Option<u64>>("other").unwrap()), (None, None));
}
