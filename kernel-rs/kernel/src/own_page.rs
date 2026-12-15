use axum::{
    extract::Path,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};

pub const MARKER: &str = "/*KERNEL_PAGE_CSS*/";

macro_rules! inline_stylesheet {
    () => {
        concat!(
            include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/own-page/theme.generated.css")),
            include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/own-page/page.css"))
        )
    };
    ($before:literal, $after:literal) => {
        concat!(
            $before,
            "<style>",
            $crate::own_page::inline_stylesheet!(),
            "</style>",
            $after) };
}
pub(crate) use inline_stylesheet;

pub const CSS: &str = inline_stylesheet!();

pub const FONTS: [(&str, &[u8]); 4] = [
    ("dm-sans.woff2", include_bytes!("own-page/dm-sans.woff2")),
    (
        "bricolage-latin.woff2",
        include_bytes!("own-page/bricolage-latin.woff2"),
    ),
    (
        "bricolage-latin-ext.woff2",
        include_bytes!("own-page/bricolage-latin-ext.woff2"),
    ),
    ("jetbrains-mono-latin.woff2", include_bytes!("own-page/jetbrains-mono-latin.woff2")), ];

pub fn style(page: &str) -> String {
    page.replacen(MARKER, CSS, 1)
}

pub fn escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            c => escaped.push(c),
        }
    }
    escaped
}

pub fn font_bytes(name: &str) -> Option<&'static [u8]> {
    FONTS
        .iter()
        .find(|(file, _)| *file == name)
        .map(|(_, bytes)| *bytes)
}

pub async fn font(Path(name): Path<String>) -> Response {
    font_response(&name)
}

pub fn font_response(name: &str) -> Response {
    match font_bytes(name) {
        Some(bytes) => (
            [
                (header::CONTENT_TYPE, "font/woff2"),
                (header::CACHE_CONTROL, "public, max-age=604800"),
            ],
            bytes,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_stylesheet_produces_the_same_html_as_the_public_template_renderer() {
        let template = "<head><style>/*KERNEL_PAGE_CSS*/</style></head>";
        assert_eq!(inline_stylesheet!("<head>", "</head>"), style(template));
    }

    #[test]
    fn the_public_renderer_replaces_at_most_the_first_marker() {
        assert_eq!(style("<main>Open the app</main>"), "<main>Open the app</main>");
        let repeated = format!("{MARKER}<style>{MARKER}</style>");
        assert_eq!(style(&repeated), format!("{CSS}<style>{MARKER}</style>"));
    }

    #[test]
    fn the_stylesheet_names_every_font_it_serves() {
        for (file, _) in FONTS {
            assert!(CSS.contains(&format!("/_konae/fonts/{file}")), "{file} is served but unused");
        }
        assert!(!CSS.to_ascii_lowercase().contains("</style"), "the stylesheet would close its own tag");
    }
}
