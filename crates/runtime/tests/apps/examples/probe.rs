//! Shows what an app observes.

wit_bindgen::generate!({ world: "test:shop/probe", generate_all });

use std::{
    collections::hash_map::RandomState,
    hash::BuildHasher,
    hint::black_box,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use exports::test::shop::on_command::{Command, Guest, Meta};
use futures::{FutureExt, StreamExt, join, stream::FuturesUnordered};
use locket::{
    events::request::Request,
    log::blob::{self, Blob},
};
use test::shop::{
    file::{self, File},
    note::{self, Note},
};
use wasip3::clocks::monotonic_clock::wait_for;
use wit_bindgen::StreamResult;

struct Probe;

export!(Probe);

fn publish(id: &str, text: String) {
    note::publish(id, Some(&Note { text }));
}

/// Returns the bits of two results that are no number, and of two operations of relaxed SIMD.
#[target_feature(enable = "relaxed-simd")]
unsafe fn numbers() -> String {
    use std::arch::wasm32::*;

    let zero = black_box(0.0_f32);
    let quotients = f32x4_div(f32x4_splat(zero), f32x4_splat(zero));
    let quotients: [u32; 4] = unsafe { std::mem::transmute(quotients) };
    let integer = i32x4_extract_lane::<0>(i32x4_relaxed_trunc_f32x4(f32x4_splat(black_box(1e10))));
    // The product is rounded only if the addition is an operation of its own.
    let factor = f32x4_splat(black_box(1.0 + f32::EPSILON * 2048.0));
    let sum = f32x4_relaxed_madd(factor, factor, f32x4_splat(-1.0 - f32::EPSILON * 4096.0));
    let sum = f32x4_extract_lane::<0>(sum).to_bits();
    format!("{:08x} {quotients:08x?} {integer:08x} {sum:08x}", (zero / zero).to_bits())
}

/// Copies a blob in parts of different sizes, and returns the sizes of those that it has received.
async fn copy(original: &Blob) -> (Blob, Vec<usize>) {
    let mut reader = blob::load(original, 0);
    let (mut writer, contents) = wit_stream::new();
    let mut sizes = Vec::new();
    let copy = async {
        for size in [1, 1000, 1 << 20].into_iter().cycle() {
            let (result, part) = reader.read(Vec::with_capacity(size)).await;
            sizes.push(part.len());
            assert!(writer.write_all(part).await.is_empty());
            if result == StreamResult::Dropped {
                break;
            }
        }
        drop(writer);
    };
    let (blob, ()) = join!(blob::store(contents), copy);
    (blob, sizes)
}

impl Guest for Probe {
    async fn handle(event: Meta, value: Option<Command>) {
        match value {
            Some(Command::Inputs) => {
                let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
                let random = RandomState::new().hash_one(0);
                publish(&event.id, format!("{time} {random}"));
            }
            Some(Command::Notes) => {
                publish("list/a", "first".into());
                publish("list/a", "second".into());
                publish("list/b", "removed".into());
                note::publish("list/b", None);
                publish("listed", "not below `list`".into());
                let read = note::read("list/a").unwrap().text;
                let ids = note::list("list").into_iter().map(|(id, _)| id);
                publish(&event.id, format!("{read}; {}", ids.collect::<Vec<_>>().join(", ")));
            }
            Some(Command::Panic) => {
                note::publish(&event.id, None);
                panic!("asked to");
            }
            Some(Command::Endless) => loop {
                black_box(());
            },
            Some(Command::Send(path)) => {
                println!("sending to {path}");
                let (_, contents) = wit_stream::new();
                let body = blob::store(contents).await;
                let request = Request { method: "GET".into(), path, headers: Vec::new(), body };
                service::send(&event.id, &request);
            }
            Some(Command::Numbers) => {
                std::thread::sleep(Duration::from_secs(600));
                publish(&event.id, unsafe { numbers() });
            }
            Some(Command::Memory) => {
                let mut memory = Vec::new();
                loop {
                    memory.push(black_box(vec![1_u8; 1 << 20]));
                }
            }
            Some(Command::Copy(original)) => {
                let (contents, sizes) = copy(&original).await;
                let middle = blob::load(&original, original.size / 2).collect().await.len();
                file::publish(&event.id, Some(&File { contents }));
                publish(&event.id, format!("{middle} {sizes:?}"));
            }
            Some(Command::Forge) => {
                let contents = Blob { digest: "0".repeat(64), size: 1 };
                file::publish(&event.id, Some(&File { contents }));
            }
            Some(Command::Race((one, other))) => {
                let load = async |name, blob| {
                    blob::load(&blob, 0).collect().await;
                    name
                };
                let wait = async {
                    wait_for(1_000_000_000).await;
                    "wait"
                };
                let running = [
                    load("one", one).boxed_local(),
                    load("other", other).boxed_local(),
                    wait.boxed_local(),
                ];
                let order = running.into_iter().collect::<FuturesUnordered<_>>();
                let order = order.collect::<Vec<_>>().await;
                publish(&event.id, order.join(" "));
            }
            None => {}
        }
    }
}
