//! `html`: `escape`/`unescape` for HTML text.

use super::ModuleDef;
use super::*;

fn html_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "escape" => {
            let Some(text) = args.first().and_then(|value| value::as_str(*value)) else {
                return exc::raise_with_message(TYPE_ERROR, "escape() argument must be str");
            };
            let quote = args.get(1).is_none_or(|value| value::truthy(*value));
            let mut out = String::with_capacity(text.len());
            for character in text.chars() {
                match character {
                    '&' => out.push_str("&amp;"),
                    '<' => out.push_str("&lt;"),
                    '>' => out.push_str("&gt;"),
                    '"' if quote => out.push_str("&quot;"),
                    '\'' if quote => out.push_str("&#x27;"),
                    other => out.push(other),
                }
            }
            value::str_alloc(out)
        }
        "unescape" => {
            let Some(text) = args.first().and_then(|value| value::as_str(*value)) else {
                return exc::raise_with_message(TYPE_ERROR, "unescape() argument must be str");
            };
            value::str_alloc(
                text.replace("&amp;", "&")
                    .replace("&lt;", "<")
                    .replace("&gt;", ">")
                    .replace("&quot;", "\"")
                    .replace("&#x27;", "'"),
            )
        }
        _ => missing_attribute("html", function),
    }
}

/// Entry point consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(html_call),
    ..ModuleDef::EMPTY
};
