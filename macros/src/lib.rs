//! `component!`: a crate's `world.wit` as Rust.
//!
//! The macro reads `world.wit` beside the calling crate's `Cargo.toml`. For each package a line of
//! the world names it writes the package's five interfaces, and generates the bindings of those
//! lines with wit-bindgen through `locket`. WASI is the `wasip3` crate's: a route of `wasi:cli/run`
//! or `wasi:http/handler` implements its export.

use std::collections::BTreeSet;
use std::path::PathBuf;

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned as _;
use syn::{LitStr, Token};
use world::{Interface, Line, Wasi, World};

/// The WIT of `locket:plug@1.0.0`.
const PLUG_WIT: &str = include_str!("../../locket/wit/plug.wit");

/// The WIT of a named package's five interfaces, with `{package}` for its name and version.
const PACKAGE_WIT: &str = include_str!("../../locket/wit/package.wit");

/// Implements the world of `world.wit`, beside the crate's `Cargo.toml`, with the functions routed
/// to it, and gives the crate `WORLD`, a `locket::Client` of the world's imports.
///
/// Each route is `"<line>" => function`, the line named with no version:
///
/// | Route | Function |
/// |---|---|
/// | `"<package>/handler"` | `async fn(Principal, P) -> locket::Result<Vec<u8>>`, where `P` is the package's `locket::Package` |
/// | `"<package>/handler"` | `async fn(Principal, Import, Vec<u8>) -> locket::Result<Vec<u8>>`, over the request's bytes |
/// | `"<topic>/consumer"` | `async fn(Record<E>) -> locket::Result<()>`, where `E::TOPIC` is the topic |
/// | `"wasi:http/handler"` | `async fn(Request) -> Result<Response, ErrorCode>`, of `wasip3::http::types` |
/// | `"wasi:cli/run"` | `async fn() -> Result<(), ()>` |
///
/// A handler of the first form takes the request decoded as the package's wire type: a `match`
/// over its operations, answering each with `locket::respond::<R>`, which takes only `R`'s
/// response. The second form takes the import the request was sent on and its bytes, for a
/// handler whose wire type depends on the import's interface, as `log`'s does.
///
/// Every `handler` and `consumer` line of the world is routed, and so are `wasi:http/handler` and
/// `wasi:cli/run` where the world exports them. A line the routes leave out, a route of a line
/// the world does not state, and a function that takes another package's wire type or another
/// topic's event fail the build.
///
/// A consumer takes the events of its topic for the component from the instance's start. It
/// polls, calls its function with each event in the order of their offsets, and commits each
/// with the function's result; an event that does not decode is committed rejected. A poll that
/// returned nothing or failed, and a failed commit, is sent again after a wait that doubles from
/// 100 ms to 10 s. The consumers run in `wasi:cli/run`, which the macro exports where the world
/// has a consumer, beside the function routed to it; `run` returns where that function fails.
///
/// `WORLD` implements `locket::Client` over the world's imports. A method that sends on an import
/// the world does not state fails `cargo build`, though not `cargo check`: `send` of a request
/// whose package's `client` it does not import, `publish` of an event whose topic's `producer` it
/// does not import, and so on.
///
/// A world imports `locket:blob/store@1.0.0` to add and read blobs, with `locket::blob`;
/// `locket:proc/proc@1.0.0` to run the programs the component is granted, with
/// `locket::proc::run`; and `wasi:config/store@0.2.0-rc.1` to read its settings, with
/// `locket::config::get`: its own, and those `locket::setting` names. The `wasip3` crate reaches
/// the rest of WASI.
///
/// Natively the macro expands without the exports of WASI, so that a component's unit tests run;
/// a send of `WORLD` panics there.
///
/// # Examples
///
/// ```ignore
/// // world.wit
/// // package component:prover;
/// //
/// // world prover {
/// //     export verify:prover/handler@1.0.0;
/// //     import verify:jobs/consumer@1.0.0;
/// //     import verify:proofs/producer@1.0.0;
/// //     import locket:blob/store@1.0.0;
/// // }
/// use locket::{Client as _, Principal, Record, blob, respond};
///
/// locket::component! {
///     "verify:prover/handler" => handle,
///     "verify:jobs/consumer" => job,
/// }
///
/// async fn handle(principal: Principal, request: Prover) -> locket::Result<Vec<u8>> {
///     match request {
///         Prover::Prove(prove) => Ok(respond::<Prove>(&self::prove(prove).await?)),
///         Prover::Verify(verify) => Ok(respond::<Verify>(&self::verify(verify)?)),
///     }
/// }
///
/// async fn job(record: Record<Job>) -> locket::Result<()> {
///     let proof = blob::add_bytes("application/octet-stream", prove_job(record)?).await?;
///     WORLD.publish(&Proof { proof }).await?;
///     Ok(())
/// }
/// ```
#[proc_macro]
pub fn component(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let routes = syn::parse_macro_input!(input as Routes);
    expand(&routes).unwrap_or_else(syn::Error::into_compile_error).into()
}

/// A line of the world and the function that implements it.
struct Route {
    line: LitStr,
    function: syn::Path,
}

impl Parse for Route {
    fn parse(input: ParseStream<'_>) -> syn::Result<Route> {
        let line = input.parse()?;
        input.parse::<Token![=>]>()?;
        let function = input.parse()?;
        Ok(Route { line, function })
    }
}

/// The routes of `component!`, separated by commas.
struct Routes(Punctuated<Route, Token![,]>);

impl Parse for Routes {
    fn parse(input: ParseStream<'_>) -> syn::Result<Routes> {
        Ok(Routes(Punctuated::parse_terminated(input)?))
    }
}

/// What a route implements.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Target<'a> {
    /// A package's `handler`.
    Handler(&'a Line),
    /// A topic's `consumer`.
    Consumer(&'a Line),
    /// `wasi:http/handler`.
    Http,
    /// `wasi:cli/run`.
    Run,
}

/// Returns an error at the macro's call.
fn error(message: impl std::fmt::Display) -> syn::Error {
    syn::Error::new(Span::call_site(), message)
}

fn expand(routes: &Routes) -> syn::Result<TokenStream> {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").map_err(error)?);
    let path = root.join("world.wit");
    let source = std::fs::read_to_string(&path)
        .map_err(|cause| error(format!("cannot read `{}`: {cause}", path.display())))?;
    let world =
        World::parse(&source).map_err(|cause| error(format!("`{}`: {cause}", path.display())))?;

    let mut targets: Vec<(Target<'_>, &syn::Path)> = Vec::new();
    for route in &routes.0 {
        let target = target(&world, &route.line)?;
        if targets.iter().any(|(routed, _)| *routed == target) {
            let message = format!("`{}` is routed twice", route.line.value());
            return Err(syn::Error::new(route.line.span(), message));
        }
        targets.push((target, &route.function));
    }
    let routed = |target: Target<'_>| targets.iter().any(|(routed, _)| *routed == target);
    for line in &world.lines {
        let target = match line.interface {
            Interface::Handler => Target::Handler(line),
            Interface::Consumer => Target::Consumer(line),
            Interface::Client | Interface::Producer | Interface::Reader => continue,
        };
        if !routed(target) {
            return Err(error(format!("no function is routed to `{line}`")));
        }
    }
    for (wasi, target) in [(Wasi::HttpHandler, Target::Http), (Wasi::CliRun, Target::Run)] {
        if world.wasi.contains(&wasi) && !routed(target) {
            return Err(error(format!("no function is routed to `export {wasi}`")));
        }
    }

    let name = std::env::var("CARGO_PKG_NAME").map_err(error)?;
    let mut items = bindings(&world, &name);
    items.extend(client(&world));
    let mut handlers = false;
    let mut consumers = Vec::new();
    let mut run = None;
    for &(target, function) in &targets {
        match target {
            Target::Handler(line) => {
                handlers = true;
                items.extend(handler(line, function));
            }
            Target::Consumer(line) => {
                let topic = &line.package;
                items.extend(quote_spanned! {function.span()=>
                    const _: () = ::locket::__private::consumed(&#function, #topic);
                });
                consumers.push(function);
            }
            Target::Http => items.extend(http(function)),
            Target::Run => run = Some(function),
        }
    }
    if handlers {
        items.extend(quote!(__bindings::export!(__World with_types_in __bindings);));
    }
    if !consumers.is_empty() || run.is_some() {
        items.extend(command(&consumers, run));
    }

    let path = path.display().to_string();
    Ok(quote! {
        const _: &[u8] = include_bytes!(#path);
        #items
    })
}

/// Returns what the route of `line` implements.
fn target<'a>(world: &'a World, line: &LitStr) -> syn::Result<Target<'a>> {
    let name = line.value();
    let refuse = |message: String| syn::Error::new(line.span(), message);
    let wasi = match name.as_str() {
        "wasi:http/handler" => Some((Wasi::HttpHandler, Target::Http)),
        "wasi:cli/run" => Some((Wasi::CliRun, Target::Run)),
        _ => None,
    };
    if let Some((wasi, target)) = wasi {
        if !world.wasi.contains(&wasi) {
            return Err(refuse(format!("the world does not export `{wasi}`")));
        }
        return Ok(target);
    }
    let routable = || {
        refuse(format!(
            "`{name}` is not routed: a route implements a package's `handler`, a topic's \
             `consumer`, `wasi:http/handler` or `wasi:cli/run`"
        ))
    };
    let (package, interface) = name.rsplit_once('/').ok_or_else(routable)?;
    let interface: Interface = interface.parse().map_err(|_| routable())?;
    if !matches!(interface, Interface::Handler | Interface::Consumer) {
        return Err(routable());
    }
    let named = |line: &&Line| {
        line.interface == interface
            && line.package.rsplit_once('@').is_some_and(|(name, _)| name == package)
    };
    let mut lines = world.lines.iter().filter(named);
    match (lines.next(), lines.next()) {
        (Some(line), None) if interface == Interface::Handler => Ok(Target::Handler(line)),
        (Some(line), None) => Ok(Target::Consumer(line)),
        (None, _) => Err(refuse(format!("the world states no `{name}`"))),
        (Some(_), Some(_)) => Err(refuse(format!("the world states `{name}` of two major versions"))),
    }
}

/// Returns the bindings of the world's lines, which wit-bindgen generates in `__bindings`, as a
/// world named for the crate `name`. Natively, each export's symbol also carries the crate's name
/// as its prefix. wit-bindgen names the world's symbol by the world, and an export's by its
/// interface, so these keep the symbols of two components that export one package's `handler`
/// apart in one native binary.
fn bindings(world: &World, name: &str) -> TokenStream {
    if world.lines.is_empty() {
        return TokenStream::new();
    }
    let packages: BTreeSet<&str> = world.lines.iter().map(|line| line.package.as_str()).collect();
    let mut wit = String::from("package locket:component;\n");
    wit.push_str(&nested(PLUG_WIT, "locket:plug@1.0.0"));
    for package in packages {
        let package = world::wit_package(package).expect("`World::parse` names a package `<name>@<major>`");
        wit.push_str(&nested(PACKAGE_WIT, &package));
    }
    wit.push_str(&format!("world %{} {{\n", name.replace('_', "-")));
    for line in &world.lines {
        wit.push_str(&format!("    {line};\n"));
    }
    wit.push_str("}\n");
    let prefix = format!("{}_", name.replace('-', "_"));
    quote! {
        #[cfg(target_arch = "wasm32")]
        #[doc(hidden)]
        #[allow(dead_code, unused_imports, unreachable_pub, missing_docs, clippy::all)]
        mod __bindings {
            ::locket::__private::generate!({
                inline: #wit,
                path: [],
                runtime_path: "::locket::__private::wit_bindgen::rt",
                with: { "locket:plug/types@1.0.0": ::locket::__private::types },
                generate_all,
            });
        }

        #[cfg(not(target_arch = "wasm32"))]
        #[doc(hidden)]
        #[allow(dead_code, unused_imports, unreachable_pub, missing_docs, clippy::all)]
        mod __bindings {
            ::locket::__private::generate!({
                inline: #wit,
                path: [],
                runtime_path: "::locket::__private::wit_bindgen::rt",
                with: { "locket:plug/types@1.0.0": ::locket::__private::types },
                generate_all,
                export_prefix: #prefix,
            });
        }
    }
}

/// Returns the WIT file `source` as the package `package` nested in another file.
fn nested(source: &str, package: &str) -> String {
    let mut nested = String::new();
    for line in source.lines() {
        if line.starts_with("package ") && line.ends_with(';') {
            nested.push_str(&format!("package {package} {{\n"));
        } else {
            nested.push_str(line);
            nested.push('\n');
        }
    }
    nested.push_str("}\n");
    nested
}

/// Returns the identifier wit-bindgen names the module of the WIT name `name` by.
fn module(name: &str) -> syn::Ident {
    /// The words of Rust wit-bindgen escapes with a trailing `_`.
    const KEYWORDS: [&str; 50] = [
        "as", "break", "const", "continue", "crate", "else", "enum", "extern", "false", "fn",
        "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
        "return", "self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use",
        "where", "while", "async", "await", "dyn", "abstract", "become", "box", "do", "final",
        "macro", "override", "priv", "typeof", "unsized", "virtual", "yield", "try",
    ];
    let name = name.to_lowercase().replace('-', "_");
    if KEYWORDS.contains(&name.as_str()) {
        return format_ident!("{name}_");
    }
    format_ident!("{name}")
}

/// Returns the path of the bindings of `line`'s interface, below `__bindings` or its `exports`.
fn interface(line: &Line) -> TokenStream {
    let (name, _) = line.package.split_once('@').expect("a line's package has its major version");
    let (namespace, package) = name.split_once(':').expect("a package's name has its namespace");
    let (namespace, package) = (module(namespace), module(package));
    let interface = module(line.interface.as_str());
    quote!(#namespace::#package::#interface)
}

/// Returns the name of `interface`'s variant of `locket::Interface`.
fn variant(interface: Interface) -> syn::Ident {
    syn::Ident::new(&format!("{interface:?}"), Span::call_site())
}

/// Returns `__World`, `WORLD`, and its `locket::Client` over the world's imports.
fn client(world: &World) -> TokenStream {
    let imports: Vec<&Line> = world.lines.iter().filter(|line| !line.interface.is_export()).collect();
    let listed = imports.iter().map(|line| {
        let package = &line.package;
        let variant = variant(line.interface);
        quote!((#package, ::locket::Interface::#variant))
    });
    let arms = imports.iter().map(|line| {
        let package = &line.package;
        let variant = variant(line.interface);
        let interface = interface(line);
        quote! {
            (#package, ::locket::Interface::#variant) => __bindings::#interface::send(request).await,
        }
    });
    quote! {
        /// The world of `world.wit`, which implements its exports and sends on its imports.
        #[doc(hidden)]
        #[derive(Debug, Clone, Copy)]
        pub(crate) struct __World;

        /// The world of `world.wit`: a `locket::Client` of its imports.
        #[allow(dead_code)]
        pub(crate) static WORLD: __World = __World;

        impl ::locket::Client for __World {
            const IMPORTS: ::core::option::Option<&'static [(&'static str, ::locket::Interface)]> =
                ::core::option::Option::Some(&[#(#listed),*]);

            #[allow(unused_variables, unreachable_code)]
            fn send_bytes(
                &self,
                package: &str,
                interface: ::locket::Interface,
                request: ::std::vec::Vec<u8>,
            ) -> impl ::core::future::Future<Output = ::locket::Result<::std::vec::Vec<u8>>> {
                async move {
                    let response: ::core::result::Result<
                        ::std::vec::Vec<u8>,
                        ::locket::__private::types::Error,
                    > = match (package, interface) {
                        #(#arms)*
                        _ => {
                            return ::core::result::Result::Err(
                                ::locket::__private::unimported(package, interface),
                            );
                        }
                    };
                    response.map_err(::locket::Error::from)
                }
            }
        }
    }
}

/// Returns the export of `line`, a package's `handler`, by `function`.
fn handler(line: &Line, function: &syn::Path) -> TokenStream {
    let interface = interface(line);
    let package = &line.package;
    let types = quote!(::locket::__private::types);
    let check = quote_spanned! {function.span()=>
        const _: () = ::locket::__private::handled(&#function, #package);
    };
    quote! {
        impl __bindings::exports::#interface::Guest for __World {
            async fn handle(
                principal: #types::Principal,
                import: #types::Import,
                request: ::std::vec::Vec<u8>,
            ) -> ::core::result::Result<::std::vec::Vec<u8>, #types::Error> {
                ::locket::__private::handle(principal, import, request, #function).await
            }
        }

        #check
    }
}

/// Returns the export of `wasi:http/handler` by `function`.
fn http(function: &syn::Path) -> TokenStream {
    let wasip3 = quote!(::locket::__private::wasip3);
    quote! {
        #[cfg(target_arch = "wasm32")]
        impl #wasip3::exports::http::handler::Guest for __World {
            async fn handle(
                request: #wasip3::http::types::Request,
            ) -> ::core::result::Result<#wasip3::http::types::Response, #wasip3::http::types::ErrorCode> {
                #function(request).await
            }
        }

        #[cfg(target_arch = "wasm32")]
        #wasip3::http::service::export!(__World);

        #[cfg(not(target_arch = "wasm32"))]
        const _: () = {
            let _ = #function;
        };
    }
}

/// Returns the export of `wasi:cli/run`, which runs `consumers` beside `run`.
fn command(consumers: &[&syn::Path], run: Option<&syn::Path>) -> TokenStream {
    let wasip3 = quote!(::locket::__private::wasip3);
    let routed = match run {
        Some(run) => quote!(#run()),
        None => quote!(::core::future::ready(::core::result::Result::Ok(()))),
    };
    let native = run.map(|run| {
        quote! {
            #[cfg(not(target_arch = "wasm32"))]
            const _: () = {
                let _ = #run;
            };
        }
    });
    quote! {
        #[cfg(target_arch = "wasm32")]
        impl #wasip3::exports::cli::run::Guest for __World {
            async fn run() -> ::core::result::Result<(), ()> {
                ::locket::__private::run(
                    ::std::vec![#(::locket::__private::consumer(&WORLD, #consumers)),*],
                    #routed,
                )
                .await
            }
        }

        #[cfg(target_arch = "wasm32")]
        #wasip3::cli::command::export!(__World);

        #native
    }
}
