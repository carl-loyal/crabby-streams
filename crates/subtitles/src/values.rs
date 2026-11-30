use serde_json::Value;

pub(crate) fn is_falsy(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(flag) => !flag,
        Value::Number(number) => number.as_f64() == Some(0.0),
        Value::String(text) => text.is_empty(),
        Value::Array(list) => list.is_empty(),
        Value::Object(map) => map.is_empty(),
    }
}

pub(crate) fn is_set(value: Option<&Value>) -> bool {
    value.is_some_and(|value| !is_falsy(value))
}

pub(crate) fn number(value: Option<&Value>) -> Option<u32> {
    let value = value?;
    value
        .as_u64()
        .and_then(|number| u32::try_from(number).ok())
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

pub(crate) fn positive(value: Option<&Value>) -> Option<u32> {
    number(value).filter(|number| *number > 0)
}

pub(crate) fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(value) if !is_falsy(value) => value.to_string(),
        _ => String::new(),
    }
}

pub(crate) fn first_text(first: Option<&Value>, second: Option<&Value>) -> String {
    let found = text(first);
    if found.is_empty() {
        text(second)
    } else {
        found
    }
}
