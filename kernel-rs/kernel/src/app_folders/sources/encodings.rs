use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result};
use base64::Engine;
use serde::Deserialize;
use serde_json::Value;

pub type Files = BTreeMap<String, Vec<u8>>;

#[derive(Clone, Copy, serde::Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceEncoding {
    Base64,
}

pub type SourceEncodings = BTreeMap<String, SourceEncoding>;

pub(crate) fn document_encodings(source: &Value) -> Result<SourceEncodings> {
    Ok(Option::<SourceEncodings>::deserialize(&source["encodings"])?.unwrap_or_default())
}

pub(crate) fn encode_file(bytes: Vec<u8>, binary: bool) -> (String, bool) {
    let bytes = if binary {
        bytes
    } else {
        match String::from_utf8(bytes) {
            Ok(text) => return (text, false),
            Err(error) => error.into_bytes(),
        }
    };
    (base64::engine::general_purpose::STANDARD.encode(bytes), true)
}

pub fn decode(files: &HashMap<String, String>, encodings: &HashMap<String, String>) -> Result<Files, String> {
    decode_files(files, encodings).map_err(|error| match error {
        EncodingError::Missing(path) => format!("The sources name an encoding for app/{path}, which they do not hold."),
        EncodingError::Unsupported(path, encoding) => {
            format!("The sources encode app/{path} as {encoding}. The only encoding is base64.")
        }
        EncodingError::Base64(path) => format!("app/{path} is marked base64 but is not valid base64."),
    })
}

pub(crate) enum EncodingError<'a> {
    Missing(&'a str),
    Unsupported(&'a str, &'a str),
    Base64(&'a str),
}

pub(crate) fn decode_files<'a, Output: FromIterator<(String, Vec<u8>)>>(
    files: &'a HashMap<String, String>,
    encodings: &'a HashMap<String, String>,
) -> Result<Output, EncodingError<'a>> {
    for (path, encoding) in encodings {
        if !files.contains_key(path) {
            return Err(EncodingError::Missing(path));
        }
        if encoding != "base64" {
            return Err(EncodingError::Unsupported(path, encoding));
        }
    }
    files
        .iter()
        .map(|(path, contents)| {
            let bytes = if encodings.contains_key(path) {
                base64::engine::general_purpose::STANDARD.decode(contents).map_err(|_| EncodingError::Base64(path))?
            } else {
                contents.as_bytes().to_vec()
            };
            Ok((path.clone(), bytes))
        })
        .collect()
}

pub fn decode_document(source: &Value) -> Result<Files> {
    let files = HashMap::<String, String>::deserialize(&source["files"])
        .context("The sources' files must map each path to a string.")?;
    let encodings = match &source["encodings"] {
        Value::Null => HashMap::new(),
        value => HashMap::<String, String>::deserialize(value)
            .context("The sources' encodings must map each path to \"base64\".")?,
    };
    decode(&files, &encodings).map_err(anyhow::Error::msg)
}
