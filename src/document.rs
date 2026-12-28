//! Read a single bounded document for Compose comparisons and Kubernetes manifests. Never expand aliases, tags,
//! environment variables or files. Parser errors may contain user input, so keep them private.
use saphyr_parser::{Event, ParseOptions, Parser, ScalarStyle, StrInput};
use serde_json::{Map, Value};

pub(crate) const MAX: usize = 64 * 1024;
const INVALID: &str = "无法读取配置。请检查缩进和语法，只提交一个 YAML 或 JSON 文档。";
const COMPLEX: &str = "配置过长或嵌套过深。请精简至 64 KiB 以内，只保留需要对照的字段。";
const SPECIAL: &str = "暂不展开锚点、别名、合并键或自定义标签。请改用已经展开并脱敏的配置。";

struct Document<'a> {
    parser: Parser<'a, StrInput<'a>>,
    typed: bool,
    left: usize,
}

impl<'a> Document<'a> {
    fn next(&mut self) -> Result<Event<'a>, &'static str> {
        self.left = self.left.checked_sub(1).ok_or(COMPLEX)?;
        let (event, _) = self.parser.next().and_then(Result::ok).ok_or(INVALID)?;
        match event {
            Event::MappingStart(0, None)
            | Event::SequenceStart(0, None)
            | Event::Scalar(_, _, 0, None) => Ok(event),
            Event::MappingStart(..)
            | Event::SequenceStart(..)
            | Event::Scalar(..)
            | Event::Alias(_) => Err(SPECIAL),
            _ => Ok(event),
        }
    }

    fn read(&mut self, first: Event<'a>, depth: u8) -> Result<Value, &'static str> {
        if depth > 16 {
            return Err(COMPLEX);
        }
        match first {
            Event::MappingStart(..) => {
                let mut object = Map::new();
                loop {
                    let name = match self.next()? {
                        Event::MappingEnd => break,
                        Event::Scalar(key, ..) if !key.is_empty() => key.into_owned(),
                        _ => return Err(INVALID),
                    };
                    if name == "<<" {
                        return Err(SPECIAL);
                    }
                    if object.contains_key(&name) {
                        return Err(
                            "配置里有重复字段。请确认每个服务名和同一层级的字段只出现一次。",
                        );
                    }
                    let event = self.next()?;
                    object.insert(name, self.read(event, depth + 1)?);
                }
                Ok(Value::Object(object))
            }
            Event::SequenceStart(..) => {
                let mut array = Vec::new();
                loop {
                    let event = self.next()?;
                    if event == Event::SequenceEnd {
                        break;
                    }
                    array.push(self.read(event, depth + 1)?);
                }
                Ok(Value::Array(array))
            }
            Event::Scalar(data, style, ..) => {
                // Keep string spelling (port numbers, image tags and volume names).
                if style == ScalarStyle::Plain
                    && matches!(data.as_ref(), "" | "null" | "Null" | "NULL" | "~")
                {
                    Ok(Value::Null)
                } else if self.typed && style == ScalarStyle::Plain {
                    // Preserve quoted strings, Kubernetes quantities and image tags.
                    match data.as_ref() {
                        "true" | "True" | "TRUE" => Ok(Value::Bool(true)),
                        "false" | "False" | "FALSE" => Ok(Value::Bool(false)),
                        s => Ok(serde_json::from_str::<serde_json::Number>(s)
                            .map(Value::Number)
                            .unwrap_or_else(|_| Value::String(data.into_owned()))),
                    }
                } else {
                    Ok(Value::String(data.into_owned()))
                }
            }
            _ => Err(INVALID),
        }
    }
}

pub(crate) fn load(input: &str) -> Result<Value, &'static str> {
    parse(input, false)
}

pub(crate) fn parse(input: &str, typed: bool) -> Result<Value, &'static str> {
    if input.len() > MAX {
        return Err(COMPLEX);
    }
    if input.trim().is_empty() || input.contains('\0') {
        return Err(INVALID);
    }
    let mut doc = Document {
        parser: Parser::new_from_str_with_options(
            input,
            ParseOptions::default().max_block_depth(16),
        ),
        typed,
        left: 4096,
    };
    if doc.next()? != Event::StreamStart || !matches!(doc.next()?, Event::DocumentStart(_)) {
        return Err(INVALID);
    }
    let first = doc.next()?;
    let result = doc.read(first, 0)?;
    if doc.next()? != Event::DocumentEnd || doc.next()? != Event::StreamEnd {
        return Err(INVALID);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_one_document_preserves_scalars_and_uses_explicit_bounds() {
        let got =
            load("version: '3.9'\nservices:\n  db: {image: 'mariadb:11'}\nvolumes:\n  data:\n")
                .unwrap();
        assert_eq!(got["services"]["db"]["image"], "mariadb:11");
        assert!(got["volumes"]["data"].is_null());
        let json = load(r#"{"ports":[{"target":80,"protocol":"tcp"}]}"#).unwrap();
        assert_eq!(json["ports"][0]["target"], "80");
        for doc in [
            "",
            "a:\na: 3",
            "a: {name: x, name: y}",
            "a: &shared {image: test}\nb: *shared",
            "a: !!str word",
            "a: {<<: {b: c}}",
            "a: 1\n---\nb: 2",
            "a: [\nsecret-example",
            "\0",
        ] {
            let msg = load(doc).unwrap_err();
            assert!(!msg.contains("secret-example"));
        }
        assert!(load(&"x".repeat(MAX + 1)).is_err());
        assert!(load(&format!("{}{}", "[".repeat(25), "]".repeat(25))).is_err());
        assert!(load(&format!("[{}]", "n,".repeat(4300))).is_err());
    }
}
