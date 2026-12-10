use std::io::{self, BufRead, Read};
use syn::{spanned::Spanned, visit::Visit, Attribute};

fn test_attr(attr: &Attribute) -> bool {
    if attr.path().segments.last().is_some_and(|segment| segment.ident == "test") {
        return true;
    }
    attr.path().is_ident("cfg")
        && attr.parse_args::<syn::Ident>().is_ok_and(|ident| ident == "test")
}

struct RustLines<'a>(&'a mut [bool]);

impl<'ast> Visit<'ast> for RustLines<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        let attrs = match item {
            syn::Item::Const(item) => &item.attrs,
            syn::Item::Enum(item) => &item.attrs,
            syn::Item::ExternCrate(item) => &item.attrs,
            syn::Item::Fn(item) => &item.attrs,
            syn::Item::ForeignMod(item) => &item.attrs,
            syn::Item::Impl(item) => &item.attrs,
            syn::Item::Macro(item) => &item.attrs,
            syn::Item::Mod(item) => &item.attrs,
            syn::Item::Static(item) => &item.attrs,
            syn::Item::Struct(item) => &item.attrs,
            syn::Item::Trait(item) => &item.attrs,
            syn::Item::TraitAlias(item) => &item.attrs,
            syn::Item::Type(item) => &item.attrs,
            syn::Item::Union(item) => &item.attrs,
            syn::Item::Use(item) => &item.attrs,
            _ => return syn::visit::visit_item(self, item),
        };
        if attrs.iter().any(test_attr) {
            let span = item.span();
            self.0[span.start().line - 1..span.end().line].fill(false);
        } else {
            syn::visit::visit_item(self, item);
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut input = io::stdin().lock();
    let mut header = String::new();
    while input.read_line(&mut header)? > 0 {
        let size: usize = header.trim().parse()?;
        header.clear();
        let mut bytes = vec![0; size];
        input.read_exact(&mut bytes)?;
        let source = String::from_utf8(bytes)?;
        let mut lines: Vec<_> = source.lines().map(|line| !line.trim().is_empty()).collect();
        let file = syn::parse_file(&source)?;
        if file.attrs.iter().any(test_attr) {
            lines.fill(false);
        } else {
            RustLines(&mut lines).visit_file(&file);
        }
        println!("{}", lines.iter().filter(|&&included| included).count());
    }
    Ok(())
}
