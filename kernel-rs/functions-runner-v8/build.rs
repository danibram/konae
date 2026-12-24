use oxc_allocator::Allocator;
use oxc_ast::ast::{Expression, Statement};
use oxc_parser::Parser;
use oxc_span::SourceType;
use std::{env, fs, path::PathBuf, process::Command};

#[path = "src/names.rs"]
#[macro_use]
mod names;

macro_rules! stubs {
    ($($name:ident),*) => {
        mod host {
            // Each stub needs an address of its own, so each returns another value.
            #[allow(non_camel_case_types)]
            enum Position { $($name),* }
            $(pub fn $name(_: &mut v8::PinScope, _: v8::FunctionCallbackArguments, mut out: v8::ReturnValue) {
                out.set_int32(Position::$name as i32);
            })*
        }
        fn references() -> Vec<v8::ExternalReference> {
            use v8::MapFnTo;
            vec![$(v8::ExternalReference { function: host::$name.map_fn_to() }),*]
        }
        fn install(scope: &mut v8::PinScope, object: v8::Local<v8::Object>) {
            $(
                let key = v8::String::new(scope, stringify!($name)).unwrap();
                let function = v8::Function::new(scope, host::$name).unwrap();
                object.set(scope, key.into(), function.into());
            )*
        }
    };
}
host_functions!(stubs);

fn main() {
    println!("cargo:rerun-if-env-changed=KONAE_STARLING_TOOLS");
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    for path in ["build.rs", "src/names.rs", "guest", "../functions-runner-wasm/guest", "../functions-guest"] {
        println!("cargo:rerun-if-changed={}", root.join(path).display());
    }
    let tools = PathBuf::from(env::var_os("KONAE_STARLING_TOOLS").expect("Set KONAE_STARLING_TOOLS to the pinned guest build tools"));
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let realm = out.join("realm.js");
    let guest = |name: &str| root.join("guest").join(name).display().to_string();
    let status = Command::new(tools.join("node_modules/.bin/esbuild"))
        .env("NODE_PATH", tools.join("node_modules"))
        .arg(guest("realm.js"))
        .args(["--bundle", "--format=iife", "--platform=neutral", "--target=esnext", "--main-fields=module,main"])
        .args(["--define:__KONAE_BUILD_TIMESTAMP__=0", "--log-level=warning"])
        .arg(format!("--alias:konae:worker/host={}", guest("host.js")))
        .arg(format!("--alias:konae:worker/crypto={}", guest("host.js")))
        .arg(format!("--outfile={}", realm.display()))
        .status()
        .expect("run esbuild");
    assert!(status.success(), "Could not bundle the V8 realm");
    fs::write(out.join("realm.bin"), &*snapshot(&with_bindings(&fs::read_to_string(realm).unwrap()))).unwrap();
}

/// Lets `harden.js` find every variable at the top of the bundle. App code can reach objects of the guest that no
/// global names, such as the read requests inside a stream, and a list written by hand would miss some.
fn with_bindings(source: &str) -> String {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, SourceType::cjs()).parse();
    let [Statement::ExpressionStatement(statement)] = &parsed.program.body[..] else { panic!("the realm is not one statement") };
    let Expression::CallExpression(call) = &statement.expression else { panic!("the realm is not a call") };
    let Expression::ArrowFunctionExpression(realm) = call.callee.get_inner_expression() else { panic!("the realm is not a function") };
    let mut names = Vec::new();
    for statement in &realm.body.statements {
        let Some(declaration) = statement.as_declaration() else { continue };
        if let Some(id) = declaration.id() {
            names.push(id.name.to_string());
        } else if let oxc_ast::ast::Declaration::VariableDeclaration(variables) = declaration {
            names.extend(variables.declarations.iter().flat_map(|variable| variable.id.get_binding_identifiers()).map(|id| id.name.to_string()));
        }
    }
    assert!(names.len() > 100, "the realm has more variables than {}", names.len());
    let end = realm.body.span.end as usize - 1;
    format!("{}\nglobalThis.__bindings = () => [{}];\n{}", &source[..end], names.join(", "), &source[end..])
}

fn snapshot(source: &str) -> v8::StartupData {
    v8::V8::initialize_platform(v8::new_default_platform(0, false).make_shared());
    v8::V8::initialize();
    let mut isolate = v8::Isolate::snapshot_creator(Some(references().into()), None);
    {
        v8::scope!(let scope, &mut isolate);
        let empty = v8::Context::new(scope, Default::default());
        scope.set_default_context(empty);
        let context = v8::Context::new(scope, Default::default());
        {
            let scope = &mut v8::ContextScope::new(scope, context);
            let host = v8::Object::new(scope);
            install(scope, host);
            let key = v8::String::new(scope, "__host").unwrap();
            context.global(scope).set(scope, key.into(), host.into());
            v8::tc_scope!(let scope, scope);
            let code = v8::String::new(scope, source).unwrap();
            let ran = v8::Script::compile(scope, code, None).and_then(|script| script.run(scope));
            if ran.is_none() {
                let error = scope.exception().unwrap();
                eprintln!("the realm failed: {}", error.to_rust_string_lossy(scope));
                std::process::exit(1);
            }
        }
        assert_eq!(scope.add_context(context), 0);
    }
    isolate.create_blob(v8::FunctionCodeHandling::Keep).unwrap()
}
