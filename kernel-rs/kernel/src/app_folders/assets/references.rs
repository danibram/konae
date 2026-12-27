use anyhow::{Result, ensure};
use cssparser::{Parser, Token as Css};
use html5ever::tokenizer::{
    BufferQueue, StartTag, TagToken, Token, TokenSink, TokenSinkResult, Tokenizer, states::RawKind,
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    fs::File,
    io::BufReader,
    path::Path,
};
use url::Url;

use super::{Upload, checked_file, read_index};

pub fn validate_references<'a>(
    files: impl IntoIterator<Item = (&'a str, &'a [u8])>,
    live: &Path,
    upload: Option<&Upload>,
) -> Result<()> {
    let dist: HashMap<_, _> = files.into_iter().collect();
    let index = upload
        .map(|upload| -> Result<HashSet<String>> {
            Ok(read_index(BufReader::new(File::open(&upload.file)?))?
                .into_iter()
                .map(|e| e.path)
                .collect())
        })
        .transpose()?;
    let present = |key: &str| match &index {
        Some(files) => files.contains(key),
        None => checked_file(live, key).is_ok(),
    };
    let origin = Url::parse("https://konae.invalid/")?;
    for (&from, &bytes) in &dist {
        if let Some(key) = from.strip_prefix("assets/") {
            ensure!(!present(key), "assets/{key} also exists in dist/.");
        }
        let html = from.ends_with(".html") || from.ends_with(".htm");
        if !html && !from.ends_with(".css") {
            continue;
        }
        let mut base = origin.clone();
        base.set_path(from);
        let text = String::from_utf8_lossy(bytes);
        let mut urls = Vec::new();
        if html {
            let input = BufferQueue::default();
            input.push_back(text.as_ref().into());
            let tokenizer = Tokenizer::new(Html::default(), Default::default());
            let _ = tokenizer.feed(&input);
            tokenizer.end();
            urls = tokenizer.sink.urls.into_inner();
        } else {
            css(&text, &mut urls);
        }
        for raw in urls {
            let Ok(url) = base.join(raw.trim()) else {
                continue;
            };
            if url.origin() != origin.origin() || raw.trim().starts_with('#') {
                continue;
            }
            let decoded = percent_encoding::percent_decode_str(url.path()).decode_utf8_lossy();
            let Some(key) = decoded.strip_prefix("/assets/") else {
                continue;
            };
            ensure!(
                dist.contains_key(&decoded[1..]) || present(key),
                "{from} references {raw}, but the Capsule holds no assets/{key}."
            );
        }
    }
    Ok(())
}

#[derive(Default)]
struct Html {
    urls: RefCell<Vec<String>>,
    style: RefCell<Option<String>>,
}

impl TokenSink for Html {
    type Handle = ();
    fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
        let mut urls = self.urls.borrow_mut();
        if let Token::CharacterTokens(text) = &token {
            if let Some(style) = self.style.borrow_mut().as_mut() {
                style.push_str(text);
            }
        } else if let TagToken(tag) = token {
            let name = tag.name.as_ref();
            if tag.kind != StartTag {
                if name == "style"
                    && let Some(text) = self.style.take()
                {
                    css(&text, &mut urls);
                }
                return TokenSinkResult::Continue;
            }
            let media = matches!(
                name,
                "img" | "source" | "audio" | "video" | "track" | "embed"
            );
            let link = name == "link"
                && tag.attrs.iter().any(|a| {
                    &*a.name.local == "rel"
                        && a.value.split_ascii_whitespace().any(|rel| {
                            matches!(
                                rel.to_ascii_lowercase().as_str(),
                                "icon"
                                    | "stylesheet"
                                    | "preload"
                                    | "modulepreload"
                                    | "manifest"
                                    | "prefetch"
                                    | "apple-touch-icon"
                                    | "mask-icon"
                            )
                        })
                });
            for attr in &tag.attrs {
                let value = &attr.value;
                match attr.name.local.as_ref() {
                    "style" => css(value, &mut urls),
                    "src" if media || name == "script" => urls.push(value.to_string()),
                    "poster" if name == "video" => urls.push(value.to_string()),
                    "href" if link => urls.push(value.to_string()),
                    "srcset" if media => urls.extend(value.split(',').filter_map(|item| {
                        item.split_ascii_whitespace().next().map(str::to_owned)
                    })),
                    _ => {}
                }
            }
            match name {
                "style" => {
                    self.style.replace(Some(String::new()));
                    return TokenSinkResult::RawData(RawKind::Rawtext);
                }
                "script" => return TokenSinkResult::RawData(RawKind::ScriptData),
                "title" | "textarea" => return TokenSinkResult::RawData(RawKind::Rcdata),
                _ => {}
            }
        }
        TokenSinkResult::Continue
    }
}

fn css(text: &str, urls: &mut Vec<String>) {
    fn scan(parser: &mut Parser<'_>, urls: &mut Vec<String>, depth: usize) {
        while let Ok(token) = parser.next() {
            match token {
                Css::UnquotedUrl(url) => urls.push(url.to_string()),
                Css::AtKeyword(key) if key.eq_ignore_ascii_case("import") => {
                    if let Ok(url) = parser.try_parse(|p| p.expect_url_or_string()) {
                        urls.push(url.to_string());
                    }
                }
                Css::Function(name) if name.eq_ignore_ascii_case("url") => {
                    if let Ok(url) =
                        parser.parse_nested_block::<_, _, ()>(|p| Ok(p.expect_string_cloned()?))
                    {
                        urls.push(url.to_string());
                    }
                }
                Css::Function(_)
                | Css::CurlyBracketBlock
                | Css::ParenthesisBlock
                | Css::SquareBracketBlock
                    if depth < 64 =>
                {
                    let _ = parser.parse_nested_block::<_, _, ()>(|p| {
                        scan(p, urls, depth + 1);
                        Ok(())
                    });
                }
                _ => {}
            }
        }
    }
    scan(&mut Parser::new(text), urls, 0)
}
