//! `component!`: a crate's `world.wit` as Rust.
//!
//! The macro reads `world.wit` beside the calling crate's `Cargo.toml`. For each package outside
//! WASI that a line names, it writes the package's five plug interfaces and `locket:plug`'s
//! `types`, and generates bindings of the world's plug lines with wit-bindgen. WASI lines are the
//! `wasip3` crate's: a route of `wasi:cli/run` or `wasi:http/handler` expands to its `export!`.
//!
//! Each route `"<package>/<interface>" => function` implements an export by `function`. The
//! crate is given `ask`, `publish` and `get`, which take a type whose component or topic the
//! world imports, and fail to compile for another.

use std::collections::BTreeMap;
use std::path::PathBuf;

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{LitStr, Token};
use wit_bindgen_core::wit_parser::Resolve;
use wit_bindgen_core::{Files, WorldGenerator as _};
use wit_bindgen_rust::{Opts, WithOption};
use world::{Direction, Line, Plug, World};

/// The WIT of `locket:plug@1.0.0`.
const PLUG: &str = include_str!("../../locket/plug.wit");

/// The WIT of a named package's five interfaces, `{package}` its name.
const PACKAGE: &str = include_str!("../../locket/package.wit");

/// The custom section of a component's answered and handled types: `locket::SECTION`.
const SECTION: &str = "locket:plug";

/// Implements the world in `world.wit` with the functions routed to its exports.
///
/// ```ignore
/// locket::component! {
///     "proof:echo/answer" => answer,
///     "wasi:cli/run" => run,
/// }
/// ```
#[proc_macro]
pub fn component(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let routes = syn::parse_macro_input!(input as Routes);
    expand(routes)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// An export and the function that implements it.
struct Route {
    export: LitStr,
    function: syn::Path,
}

impl Parse for Route {
    fn parse(input: ParseStream<'_>) -> syn::Result<Route> {
        let export = input.parse()?;
        input.parse::<Token![=>]>()?;
        let function = input.parse()?;
        Ok(Route { export, function })
    }
}

struct Routes(Punctuated<Route, Token![,]>);

impl Parse for Routes {
    fn parse(input: ParseStream<'_>) -> syn::Result<Routes> {
        Ok(Routes(Punctuated::parse_terminated(input)?))
    }
}

fn error(message: impl std::fmt::Display) -> syn::Error {
    syn::Error::new(Span::call_site(), message.to_string())
}

/// Returns a WIT name as a Rust module's.
fn module(name: &str) -> syn::Ident {
    format_ident!("{}", name.replace('-', "_"))
}

fn expand(routes: Routes) -> syn::Result<TokenStream> {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").map_err(error)?);
    let path = root.join("world.wit");
    let world = World::read(&path).map_err(error)?;
    for line in &world.lines {
        if !line.is_wasi() && line.plug().is_none() {
            return Err(error(format!(
                "`{line}` is neither WASI nor a package's ask, answer, publish, handle or read"
            )));
        }
    }
    let plugs: Vec<&Line> = world.lines.iter().filter(|line| line.plug().is_some()).collect();

    let bindings = bindings(&world, &plugs)?;
    let mut items = TokenStream::new();

    // Each export, implemented by the function routed to it.
    let mut routed = Vec::new();
    for (index, Route { export, function }) in routes.0.iter().enumerate() {
        let name = export.value();
        let line = world
            .lines
            .iter()
            .find(|line| {
                line.direction == Direction::Export && line.name().split('@').next() == Some(&name)
            })
            .ok_or_else(|| syn::Error::new(export.span(), format!("the world exports no `{name}`")))?;
        routed.push(line.name());
        items.extend(export_route(line, function, index, export.span())?);
    }
    for line in &plugs {
        if line.direction == Direction::Export && !routed.contains(&line.name()) {
            return Err(error(format!("no function is routed to `{}`", line.name())));
        }
    }

    items.extend(asks(&plugs));
    items.extend(topics(&plugs));

    let path = path.display().to_string();
    Ok(quote! {
        #[doc(hidden)]
        #[allow(dead_code, unused_imports, clippy::all)]
        mod __bindings {
            #bindings
        }

        #[doc(hidden)]
        struct __Component;

        const _: &[u8] = include_bytes!(#path);

        #items
    })
}

/// Returns wit-bindgen's bindings of the world's plug lines.
fn bindings(world: &World, plugs: &[&Line]) -> syn::Result<TokenStream> {
    let mut resolve = Resolve::default();
    resolve.push_str("plug.wit", PLUG).map_err(error)?;
    let mut packages = BTreeMap::new();
    for line in plugs {
        let package = &line.package;
        let version = package.version.as_ref().ok_or_else(|| {
            error(format!("`{line}` names no version: a plug package is `<major>.0.0`"))
        })?;
        if version.minor != 0 || version.patch != 0 || !version.pre.is_empty() {
            return Err(error(format!("`{line}`: a plug package's version is `<major>.0.0`")));
        }
        packages.insert(package.to_string(), ());
    }
    for package in packages.keys() {
        let source = PACKAGE.replace("{package}", package);
        resolve.push_str(format!("{package}.wit"), &source).map_err(error)?;
    }
    let mut source = format!("package {};\nworld {} {{\n", world.package, world.name);
    for line in plugs {
        source.push_str(&format!("    {line};\n"));
    }
    source.push_str("}\n");
    let package = resolve.push_str("world.wit", &source).map_err(error)?;
    let id = resolve
        .select_world(&[package], Some(&world.name))
        .map_err(error)?;

    let mut opts = Opts::default();
    opts.runtime_path = Some("::locket::__private::wit_bindgen::rt".to_owned());
    opts.with.push((
        "locket:plug/types@1.0.0".to_owned(),
        WithOption::Path("::locket::__private::types".to_owned()),
    ));
    opts.generate_all = true;
    let mut files = Files::default();
    opts.build()
        .generate(&mut resolve, id, &mut files)
        .map_err(|e| error(format!("{e:#}")))?;
    let (_, source) = files.iter().next().expect("wit-bindgen writes one file");
    let source = std::str::from_utf8(source).expect("wit-bindgen writes UTF-8");
    source.parse().map_err(|e| error(format!("{e}")))
}

/// Returns the implementation of the export `line` by `function`.
fn export_route(
    line: &Line,
    function: &syn::Path,
    index: usize,
    span: Span,
) -> syn::Result<TokenStream> {
    let wasip3 = quote!(::locket::__private::wasip3);
    let interface = (line.package.namespace.as_str(), line.package.name.as_str(), line.interface.as_str());
    match interface {
        ("wasi", "cli", "run") => {
            return Ok(quote! {
                impl #wasip3::exports::cli::run::Guest for __Component {
                    async fn run() -> ::core::result::Result<(), ()> {
                        #function().await
                    }
                }
                #wasip3::cli::command::export!(__Component);
            });
        }
        ("wasi", "http", "handler") => {
            return Ok(quote! {
                impl #wasip3::exports::http::handler::Guest for __Component {
                    async fn handle(
                        request: #wasip3::http::types::Request,
                    ) -> ::core::result::Result<#wasip3::http::types::Response, #wasip3::http::types::ErrorCode> {
                        #function(request).await
                    }
                }
                #wasip3::http::service::export!(__Component);
            });
        }
        _ => {}
    }
    let (namespace, package) = (module(interface.0), module(interface.1));
    let identity = line.identity();
    let record = format_ident!("__LOCKET_RECORD_{index}");
    let length = 10 + identity.len();
    let section = SECTION;
    let (guest, carried, check) = match line.plug() {
        Some(Plug::Answer) => (
            quote! {
                impl __bindings::exports::#namespace::#package::answer::Guest for __Component {
                    async fn answer(
                        caller: ::locket::Caller,
                        request: ::std::vec::Vec<u8>,
                    ) -> ::core::result::Result<::std::vec::Vec<u8>, ::locket::Refusal> {
                        ::locket::__private::answer(caller, request, #function).await
                    }
                }
            },
            quote!(::locket::Carried::Answered),
            quote!(::locket::__private::answered(&#function, #identity)),
        ),
        Some(Plug::Handle) => (
            quote! {
                impl __bindings::exports::#namespace::#package::handle::Guest for __Component {
                    async fn handle(
                        event: ::locket::plug::Event,
                    ) -> ::core::result::Result<(), ::locket::Refusal> {
                        ::locket::__private::handle(event, #function).await
                    }
                }
            },
            quote!(::locket::Carried::Handled),
            quote!(::locket::__private::handled(&#function, #identity)),
        ),
        _ => {
            return Err(syn::Error::new(
                span,
                format!("`{line}` is not routed: a package exports `answer` or `handle`"),
            ));
        }
    };
    Ok(quote! {
        #guest
        __bindings::export!(__Component with_types_in __bindings);

        const _: [u8; 8] = #check;

        #[cfg(target_arch = "wasm32")]
        #[unsafe(link_section = #section)]
        #[used]
        static #record: [u8; #length] = ::locket::__private::record::<#length>(#carried, #identity, #check);
    })
}

/// Returns `ask`, over each component the world imports `ask` of.
fn asks(plugs: &[&Line]) -> TokenStream {
    let imports: Vec<&&Line> = plugs
        .iter()
        .filter(|line| line.direction == Direction::Import && line.plug() == Some(Plug::Ask))
        .collect();
    if imports.is_empty() {
        return TokenStream::new();
    }
    let names: Vec<String> = imports.iter().map(|line| line.identity()).collect();
    let arms = imports.iter().map(|line| {
        let identity = line.identity();
        let (namespace, package) = (module(&line.package.namespace), module(&line.package.name));
        quote!(#identity => __bindings::#namespace::#package::ask::ask(request).await,)
    });
    quote! {
        /// Asks the component that answers `R`, which the world imports `ask` of.
        #[allow(dead_code)]
        pub async fn ask<R: ::locket::Request>(
            request: &R,
        ) -> ::core::result::Result<R::Reply, ::locket::Refusal> {
            const {
                assert!(
                    ::locket::__private::contains(&[#(#names),*], R::COMPONENT),
                    "`ask` takes a request of a component the world does not import `ask` of"
                )
            };
            ::locket::__private::mark(const {
                &::locket::__private::marked(
                    ::locket::Carried::Asked,
                    R::COMPONENT,
                    ::locket::request_hash::<R>(),
                )
            });
            let request = ::locket::__private::encode(request);
            let reply = match R::COMPONENT {
                #(#arms)*
                _ => ::core::unreachable!(),
            }?;
            ::locket::__private::decode(&reply)
        }
    }
}

/// Returns `publish` and `get`, over each topic the world imports `publish` or `read` of.
fn topics(plugs: &[&Line]) -> TokenStream {
    let of = |plug| -> Vec<&&Line> {
        plugs
            .iter()
            .filter(|line| line.direction == Direction::Import && line.plug() == Some(plug))
            .collect()
    };
    let mut items = TokenStream::new();
    let publishes = of(Plug::Publish);
    if !publishes.is_empty() {
        let names: Vec<String> = publishes.iter().map(|line| line.identity()).collect();
        let arms = publishes.iter().map(|line| {
            let identity = line.identity();
            let (namespace, package) = (module(&line.package.namespace), module(&line.package.name));
            quote! {
                #identity => __bindings::#namespace::#package::publish::publish(
                    key, ::core::option::Option::Some(value), ::std::vec::Vec::new(), ::core::option::Option::None,
                ).await,
            }
        });
        items.extend(quote! {
            /// Publishes `event` on its topic, which the world imports `publish` of.
            #[allow(dead_code)]
            pub async fn publish<E: ::locket::Event>(
                event: &E,
            ) -> ::core::result::Result<::locket::Published, ::locket::Refusal> {
                const {
                    assert!(
                        ::locket::__private::contains(&[#(#names),*], E::TOPIC),
                        "`publish` takes an event of a topic the world does not import `publish` of"
                    )
                };
                ::locket::__private::mark(const {
                    &::locket::__private::marked(
                        ::locket::Carried::Published,
                        E::TOPIC,
                        ::locket::event_hash::<E>(),
                    )
                });
                let key = ::locket::__private::encode(&event.key());
                let value = ::locket::__private::encode(event);
                match E::TOPIC {
                    #(#arms)*
                    _ => ::core::unreachable!(),
                }
            }
        });
    }
    let reads = of(Plug::Read);
    if !reads.is_empty() {
        let names: Vec<String> = reads.iter().map(|line| line.identity()).collect();
        let arms = reads.iter().map(|line| {
            let identity = line.identity();
            let (namespace, package) = (module(&line.package.namespace), module(&line.package.name));
            quote!(#identity => __bindings::#namespace::#package::read::get(key).await,)
        });
        items.extend(quote! {
            /// Returns the newest event of `key` on `E`'s topic, which the world imports `read`
            /// of.
            #[allow(dead_code)]
            pub async fn get<E: ::locket::Event>(
                key: &E::Key,
            ) -> ::core::result::Result<::core::option::Option<::locket::Record<E>>, ::locket::Refusal> {
                const {
                    assert!(
                        ::locket::__private::contains(&[#(#names),*], E::TOPIC),
                        "`get` takes an event of a topic the world does not import `read` of"
                    )
                };
                ::locket::__private::mark(const {
                    &::locket::__private::marked(
                        ::locket::Carried::Read,
                        E::TOPIC,
                        ::locket::event_hash::<E>(),
                    )
                });
                let key = ::locket::__private::encode(key);
                let event = match E::TOPIC {
                    #(#arms)*
                    _ => ::core::unreachable!(),
                }?;
                event.map(::locket::__private::decode_event::<E>).transpose()
            }
        });
    }
    items
}
