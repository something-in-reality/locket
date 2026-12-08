//! The import `wasi:http/handler`, whose types are the `wasip3` crate's: the kernel routes each
//! request sent on it by its authority.

#![allow(
    missing_docs,
    unreachable_pub,
    clippy::all,
    reason = "wit-bindgen's bindings"
)]

pub(crate) use bindings::wasi::http::handler::handle;

mod bindings {
    locket::__private::generate!({
        inline: "
            package locket:reverse-proxy-handler;

            package wasi:http@0.3.2 {
                interface types {
                    resource request;
                    resource response;

                    record DNS-error-payload {
                        rcode: option<string>,
                        info-code: option<u16>,
                    }

                    record TLS-alert-received-payload {
                        alert-id: option<u8>,
                        alert-message: option<string>,
                    }

                    record field-size-payload {
                        field-name: option<string>,
                        field-size: option<u32>,
                    }

                    variant error-code {
                        DNS-timeout,
                        DNS-error(DNS-error-payload),
                        destination-not-found,
                        destination-unavailable,
                        destination-IP-prohibited,
                        destination-IP-unroutable,
                        connection-refused,
                        connection-terminated,
                        connection-timeout,
                        connection-read-timeout,
                        connection-write-timeout,
                        connection-limit-reached,
                        TLS-protocol-error,
                        TLS-certificate-error,
                        TLS-alert-received(TLS-alert-received-payload),
                        HTTP-request-denied,
                        HTTP-request-length-required,
                        HTTP-request-body-size(option<u64>),
                        HTTP-request-method-invalid,
                        HTTP-request-URI-invalid,
                        HTTP-request-URI-too-long,
                        HTTP-request-header-section-size(option<u32>),
                        HTTP-request-header-size(option<field-size-payload>),
                        HTTP-request-trailer-section-size(option<u32>),
                        HTTP-request-trailer-size(field-size-payload),
                        HTTP-response-incomplete,
                        HTTP-response-header-section-size(option<u32>),
                        HTTP-response-header-size(field-size-payload),
                        HTTP-response-body-size(option<u64>),
                        HTTP-response-trailer-section-size(option<u32>),
                        HTTP-response-trailer-size(field-size-payload),
                        HTTP-response-transfer-coding(option<string>),
                        HTTP-response-content-coding(option<string>),
                        HTTP-response-timeout,
                        HTTP-upgrade-failed,
                        HTTP-protocol-error,
                        loop-detected,
                        configuration-error,
                        internal-error(option<string>),
                    }
                }

                interface handler {
                    use types.{request, response, error-code};

                    handle: async func(request: request) -> result<response, error-code>;
                }
            }

            world forward {
                import wasi:http/handler@0.3.2;
            }
        ",
        world: "locket:reverse-proxy-handler/forward",
        runtime_path: "::locket::__private::wit_bindgen::rt",
        with: {
            "wasi:http/types@0.3.2": wasip3::http::types,
            "wasi:http/handler@0.3.2": generate,
        },
    });
}
