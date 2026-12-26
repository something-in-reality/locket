//! Shows what an app observes.

wit_bindgen::generate!({ world: "test:shop/probe", generate_all });

use std::{
    collections::hash_map::RandomState,
    hash::BuildHasher,
    hint::black_box,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use exports::test::shop::on_command::{Command, Guest, Meta};
use locket::events::request::Request;
use test::shop::note::{self, Note};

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

impl Guest for Probe {
    fn handle(event: Meta, value: Option<Command>) {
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
                let request =
                    Request { method: "GET".into(), path, headers: Vec::new(), body: Vec::new() };
                service::send(&event.id, &request);
            }
            Some(Command::Numbers) => {
                std::thread::sleep(Duration::from_secs(3600));
                publish(&event.id, unsafe { numbers() });
            }
            Some(Command::Memory) => {
                let mut memory = Vec::new();
                loop {
                    memory.push(black_box(vec![1_u8; 1 << 20]));
                }
            }
            None => {}
        }
    }
}
