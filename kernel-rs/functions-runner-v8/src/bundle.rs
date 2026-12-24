//! Turns the ES module that a builder wrote into the text of a function, so that every request can run the
//! module's top-level code again and V8 keeps the compiled code and its type feedback between requests.
use oxc_allocator::Allocator;
use oxc_ast::ast::{
    ArrowFunctionExpression, AwaitExpression, BinaryExpression, Declaration, ExportDefaultDeclarationKind, ForOfStatement, Function,
    IdentifierReference, ModuleExportName, Statement, VariableDeclaration, VariableDeclarationKind,
};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType, Span};
use oxc_syntax::scope::ScopeFlags;

pub const PREFIX: &str = "(function () { \"use strict\"; ";
const ANONYMOUS_DEFAULT: &[u8] = b";({default:";
/// The parser recurses, so brackets nested much deeper than this overflow the stack of the worker. V8 reports them as an error.
const MAX_DEPTH: usize = 1000;

/// Finds the code that means something else inside a function of a script.
struct ModuleOnly<'s> {
    source: &'s str,
    functions: usize,
    /// How many of them have `arguments`, which arrow functions do not.
    with_arguments: usize,
    found: bool,
}

impl<'a> Visit<'a> for ModuleOnly<'_> {
    fn visit_function(&mut self, function: &Function<'a>, flags: ScopeFlags) {
        self.functions += 1;
        self.with_arguments += 1;
        walk::walk_function(self, function, flags);
        self.with_arguments -= 1;
        self.functions -= 1;
    }
    // A module has no `arguments`, and the function around it does.
    fn visit_identifier_reference(&mut self, identifier: &IdentifierReference<'a>) {
        self.found |= self.with_arguments == 0 && identifier.name == "arguments";
    }
    fn visit_arrow_function_expression(&mut self, function: &ArrowFunctionExpression<'a>) {
        self.functions += 1;
        walk::walk_arrow_function_expression(self, function);
        self.functions -= 1;
    }
    // A script reads `await (x)` as a call to a function with that name.
    fn visit_await_expression(&mut self, expression: &AwaitExpression<'a>) {
        self.found |= self.functions == 0;
        walk::walk_await_expression(self, expression);
    }
    fn visit_for_of_statement(&mut self, statement: &ForOfStatement<'a>) {
        self.found |= self.functions == 0 && statement.r#await;
        walk::walk_for_of_statement(self, statement);
    }
    fn visit_variable_declaration(&mut self, declaration: &VariableDeclaration<'a>) {
        self.found |= self.functions == 0 && declaration.kind == VariableDeclarationKind::AwaitUsing;
        walk::walk_variable_declaration(self, declaration);
    }
    // A script reads `a<!--b` as `a` and a comment, which could even hide the end of the function around the module.
    fn visit_binary_expression(&mut self, expression: &BinaryExpression<'a>) {
        let start = expression.right.span().start as usize;
        self.found |= start > 0 && self.source.as_bytes()[start - 1..].starts_with(b"<!--");
        walk::walk_binary_expression(self, expression);
    }
}

/// Brackets inside strings count too, which at worst sends a bundle down the module path.
fn too_deep(source: &str) -> bool {
    let mut depth = 0_usize;
    source.bytes().any(|byte| {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth > MAX_DEPTH
    })
}

/// `None` when the bundle needs a real module: it imports, re-exports, awaits at the top level or does not parse.
pub fn factory(source: &str) -> Option<String> {
    if too_deep(source) {
        return None;
    }
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, SourceType::mjs()).parse();
    if parsed.panicked || !parsed.errors.is_empty() {
        return None;
    }
    let mut module_only = ModuleOnly { source, functions: 0, with_arguments: 0, found: false };
    module_only.visit_program(&parsed.program);
    if module_only.found {
        return None;
    }
    let mut body = source.as_bytes().to_vec();
    let mut handle = None;
    let mut end_of_default = None;
    // Lines and columns stay as they were, because error reports show them.
    let blank = |body: &mut Vec<u8>, span: Span| {
        for byte in &mut body[span.start as usize..span.end as usize] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
        // The next statement could start with `(` and continue the one before the export.
        body[span.start as usize] = b';';
    };
    for statement in &parsed.program.body {
        match statement {
            Statement::ImportDeclaration(_) | Statement::ExportAllDeclaration(_) => return None,
            Statement::ExportNamedDeclaration(export) => {
                if export.source.is_some() {
                    return None;
                }
                if let Some(declaration) = &export.declaration {
                    blank(&mut body, Span::new(export.span.start, declaration.span().start));
                    if declares_handle(declaration) {
                        handle = Some("handle".to_owned());
                    }
                } else {
                    for specifier in &export.specifiers {
                        if specifier.exported.name() == "handle" {
                            let ModuleExportName::IdentifierReference(local) = &specifier.local else { return None };
                            handle = Some(local.name.to_string());
                        }
                    }
                    blank(&mut body, export.span);
                }
            }
            Statement::ExportDefaultDeclaration(export) => {
                let named = match &export.declaration {
                    ExportDefaultDeclarationKind::FunctionDeclaration(function) => function.id.is_some(),
                    ExportDefaultDeclarationKind::ClassDeclaration(class) => class.id.is_some(),
                    _ => false,
                };
                let start = export.span.start as usize;
                blank(&mut body, Span::new(export.span.start, export.declaration.span().start));
                if !named {
                    // A property gives an anonymous function or class its key as the name.
                    body[start..start + ANONYMOUS_DEFAULT.len()].copy_from_slice(ANONYMOUS_DEFAULT);
                    end_of_default = Some(export.declaration.span().end as usize);
                }
            }
            _ => {}
        }
    }
    if let Some(end) = end_of_default {
        body.splice(end..end, *b"});");
    }
    let body = String::from_utf8(body).ok()?;
    Some(format!("{PREFIX}{body}\nreturn () => ({{ handle: {} }}); }})", handle.as_deref().unwrap_or("undefined")))
}

fn declares_handle(declaration: &Declaration) -> bool {
    match declaration {
        Declaration::FunctionDeclaration(function) => function.id.as_ref().is_some_and(|id| id.name == "handle"),
        Declaration::ClassDeclaration(class) => class.id.as_ref().is_some_and(|id| id.name == "handle"),
        Declaration::VariableDeclaration(variables) => variables
            .declarations
            .iter()
            .flat_map(|variable| variable.id.get_binding_identifiers())
            .any(|id| id.name == "handle"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::factory;

    #[test]
    fn exports_become_locals_and_keep_their_position() {
        let text = factory("let run = 1;\nexport { run as handle };\nexport default class {}\n").unwrap();
        assert!(text.contains("let run = 1;\n"), "{text}");
        assert!(text.ends_with("\nreturn () => ({ handle: run }); })"), "{text}");
        assert!(text.contains("\n;({default:    class {}});\n"), "{text}");
        assert!(factory("export const { a, handle } = app;").unwrap().ends_with("return () => ({ handle: handle }); })"));
        assert!(factory("export function other() {}").unwrap().ends_with("return () => ({ handle: undefined }); })"));
    }

    #[test]
    fn modules_with_dependencies_stay_modules() {
        for source in ["import './a.js';", "export * from './a.js';", "export { handle } from './a.js';", "export {"] {
            assert_eq!(factory(source), None, "{source}");
        }
    }
}
