//! Decodes arbitrary bytes as the values of a function's parameters, as a kernel decodes a request
//! from another kernel. The first byte chooses the function from a fixed set whose parameters
//! cover records, variants, lists, options, results, strings, scalars, streams, and lists of
//! elements encoded in no bytes. The bytes either are refused or decode, and values of types a
//! kernel carries decode from their encoding to the same encoding.

#![no_main]

use std::sync::LazyLock;

use kernel::fuzz;
use kernel::fuzz::wasmtime::component::Component;
use kernel::fuzz::wasmtime::component::types::{ComponentItem, Type};
use kernel::fuzz::wasmtime::{Config, Engine, Store};
use libfuzzer_sys::fuzz_target;

/// A component that imports the functions whose parameters the target decodes. `streams` takes
/// lists of elements encoded in no bytes, which a kernel does not carry.
const FUNCTIONS: &str = r#"
    (component
      (import "functions" (instance
        (type $record (record (field "byte" u8) (field "text" string)))
        (export "record" (type $record' (eq $record)))
        (type $variant (variant (case "unit") (case "number" u32) (case "record" $record')))
        (export "variant" (type $variant' (eq $variant)))
        (type $enumeration (enum "first" "second" "third"))
        (export "enumeration" (type $enumeration' (eq $enumeration)))
        (type $flags (flags "a" "b" "c"))
        (export "flags" (type $flags' (eq $flags)))
        (type $error (variant (case "retry" string) (case "reject" string)))
        (export "error" (type $error' (eq $error)))
        (type $provision (record (field "image" (stream u8)) (field "credential" (list u8))))
        (export "provision" (type $provision' (eq $provision)))
        (export "bytes" (func (param "bytes" (list u8))))
        (export "text" (func (param "text" string) (param "char" char)))
        (export "records" (func (param "record" $record') (param "tuple" (tuple u16 string))))
        (export "variants" (func
          (param "variant" $variant') (param "enumeration" $enumeration') (param "flags" $flags')))
        (export "lists" (func (param "records" (list $record')) (param "nested" (list (list u8)))))
        (export "options" (func (param "some" (option $record')) (param "nested" (option (option u8)))))
        (export "results" (func
          (param "ok" (result u32 (error string)))
          (param "empty" (result (error $variant')))
          (param "answer" (result (list u8) (error $error')))))
        (export "scalars" (func
          (param "truth" bool)
          (param "s8" s8) (param "u8" u8) (param "s16" s16) (param "u16" u16)
          (param "s32" s32) (param "u32" u32) (param "s64" s64) (param "u64" u64)
          (param "f32" f32) (param "f64" f64)))
        (export "streams" (func
          (param "streams" (list (stream u8)))
          (param "ended" (list (tuple (stream u8) (future (result (error $error'))))))))
        (export "apply" (func
          (param "provision" (option $provision'))
          (param "ended" (tuple (stream u8) (future (result (error $error')))))))))
    )
"#;

/// The functions of [`FUNCTIONS`], in the order the first byte chooses them.
const NAMES: [&str; 10] = [
    "bytes", "text", "records", "variants", "lists", "options", "results", "scalars", "streams",
    "apply",
];

/// An engine whose components pass streams and futures, as a kernel's does.
static ENGINE: LazyLock<Engine> = LazyLock::new(|| {
    let mut config = Config::new();
    config.wasm_component_model_async(true);
    Engine::new(&config).expect("the engine is created")
});

/// The types of the parameters of each function of [`NAMES`].
static TYPES: LazyLock<Vec<Vec<Type>>> = LazyLock::new(|| {
    let engine = &*ENGINE;
    let component = Component::new(engine, FUNCTIONS).expect("the functions compile");
    let ty = component.component_type();
    let functions = ty.get_import(engine, "functions").map(|item| item.ty);
    let Some(ComponentItem::ComponentInstance(functions)) = functions else {
        panic!("the component imports an instance");
    };
    let types = NAMES.map(|name| {
        let func = functions.get_export(engine, name).map(|item| item.ty);
        let Some(ComponentItem::ComponentFunc(func)) = func else {
            panic!("the instance exports `{name}`");
        };
        func.params().map(|(_, ty)| ty).collect()
    });
    types.to_vec()
});

fuzz_target!(|bytes: &[u8]| {
    let Some((&choice, bytes)) = bytes.split_first() else {
        return;
    };
    let types = &TYPES[usize::from(choice) % TYPES.len()];
    let mut store = Store::new(&ENGINE, ());
    let Some(values) = fuzz::decode(&mut store, bytes, types) else {
        return;
    };
    if !types.iter().all(fuzz::carried) {
        return;
    }
    let encoding = fuzz::encode(&values, types).expect("values decoded are encoded");
    let again = fuzz::decode(&mut store, &encoding, types);
    assert_eq!(
        again.and_then(|again| fuzz::encode(&again, types)),
        Some(encoding),
        "values decode from their encoding to the same encoding"
    );
});
