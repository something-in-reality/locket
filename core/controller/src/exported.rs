//! The exports of a controller's component, which [`export!`](crate::export) makes.

use locket::schema::Report;

#[expect(
    missing_docs,
    reason = "wit-bindgen generates the items and documents what the WIT documents"
)]
pub mod bindings {
    wit_bindgen::generate!({
        path: ["../locket/wit"],
        world: "locket:controller/controller",
        pub_export_macro: true,
        default_bindings_module: "controller::exported::bindings",
        with: {
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:controller/resources@4.0.0": ::locket::resources,
            "locket:database/types@3.0.0": ::locket::database::types,
            "locket:database/read@3.0.0": ::locket::database::read,
            "locket:database/write@3.0.0": ::locket::database::write,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
        },
    });
}

/// Exports the [`Controller`](crate::Controller) that `$controller` returns as the component's
/// `wasi:cli/run` and `locket:controller/look`: the whole of the world `locket:controller/controller`.
/// `$beside`, if it is given, is a future without end: what else the component does. Both may fail with
/// `?`.
#[macro_export]
macro_rules! export {
    ($controller:expr) => {
        $crate::export!($controller, ::std::future::pending());
    };
    ($controller:expr, $beside:expr) => {
        const _: () = {
            use $crate::exported::bindings;

            struct Exported;

            impl bindings::exports::wasi::cli::run::Guest for Exported {
                async fn run() -> ::std::result::Result<(), ()> {
                    let ran = async { $crate::run($controller, $beside).await };
                    let ::std::result::Result::Err(error) = ran.await;
                    $crate::exported::stopped(&error);
                    ::std::result::Result::Err(())
                }
            }

            impl bindings::exports::locket::controller::look::Guest for Exported {
                async fn look(
                    part: ::std::string::String,
                ) -> $crate::exported::Result<::std::string::String> {
                    let part = $crate::exported::read(&part)?;
                    let plan = $crate::look($controller, part).await?;
                    ::std::result::Result::Ok($crate::exported::written(&plan))
                }
            }

    bindings::export!(Exported with_types_in bindings);
        };
    };
}

pub use locket::controller::{read, written};
pub use locket::schema::Result;

/// Says why the component stopped, which it never does by itself.
pub fn stopped(error: &locket::Error) {
    eprintln!("stopped: {}", Report::new(error));
}
