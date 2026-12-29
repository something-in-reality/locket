//! The spread of an infection in the SIR model, one day after another.
//!
//! The state is the event `run`. The app handles it, waits, and publishes the next day. It has read
//! the state, so the wait ends when the reader stops the simulation.

wit_bindgen::generate!({ generate_all, additional_derives: [PartialEq] });

use example::simulation::run::{self, Run};
use exports::example::simulation::on_run::{Guest as OnRun, Meta};
use http::{Method, Response, StatusCode, header};
use http_body_util::BodyExt;
use wasip3::{
    clocks::monotonic_clock::wait_for,
    exports::http::handler::Guest,
    http::types::{self, ErrorCode},
    http_compat::{Request, http_from_wasi_request, http_into_wasi_response},
};

/// The time that a day takes, in nanoseconds.
const DAY: u64 = 50_000_000;
const DAYS: u16 = 160;

struct Simulation;

export!(Simulation);
wasip3::http::service::export!(Simulation);

impl OnRun for Simulation {
    async fn handle(_: Meta, value: Option<Run>) {
        // Only the current state has a next one.
        let Some(mut run) = run::read("").filter(|run| run.running && Some(run) == value.as_ref())
        else {
            return;
        };
        wait_for(DAY).await;
        let infected = run.infected.last().copied().unwrap_or_default();
        let new = 0.3 * infected * run.susceptible;
        run.susceptible -= new;
        run.infected.push(infected + new - 0.1 * infected);
        run.running = !run.has_ended();
        run::publish("", Some(&run));
    }
}

impl Run {
    fn first() -> Self {
        Self { running: false, infected: vec![0.001], susceptible: 0.999 }
    }

    fn has_ended(&self) -> bool {
        self.infected.len() > DAYS.into()
    }
}

impl Guest for Simulation {
    async fn handle(request: types::Request) -> Result<types::Response, ErrorCode> {
        http_into_wasi_response(respond(http_from_wasi_request(request)?).await?)
    }
}

async fn respond(request: Request) -> Result<Response<String>, ErrorCode> {
    let run = run::read("").unwrap_or_else(Run::first);
    if request.method() != Method::POST {
        let response = Response::builder().header(header::CONTENT_TYPE, "text/html; charset=utf-8");
        return Ok(response.body(document(&run)).expect("the header is valid"));
    }
    let page = request.uri().path().to_owned();
    let next = match &request.collect().await?.to_bytes()[..] {
        b"do=start" if run.has_ended() => Some(Run { running: true, ..Run::first() }),
        b"do=start" => Some(Run { running: true, ..run }),
        b"do=stop" => Some(Run { running: false, ..run }),
        _ => None,
    };
    run::publish("", next.as_ref());
    let response = Response::builder().status(StatusCode::SEE_OTHER);
    Ok(response.header(header::LOCATION, page).body(String::new()).expect("the path is valid"))
}

fn document(Run { running, infected, .. }: &Run) -> String {
    let y = |share: f64| 200.0 - share * 400.0;
    let days = (0_u16..).zip(infected);
    let line = days.map(|(day, share)| format!("{},{:.1} ", 48 + day * 3, y(*share)));
    let line = line.collect::<String>();
    let shares = [0.0, 0.2, 0.4].map(|share| {
        let (y, percent) = (y(share), share * 100.0);
        format!("<path d='M48 {y}H528'/><text x=40 y={y} dy=4 text-anchor=end>{percent}%</text>")
    });
    let days = (0..=DAYS)
        .step_by(40)
        .map(|day| format!("<text x={} y=220 text-anchor=middle>{day}</text>", 48 + day * 3));
    let axes = shares.into_iter().chain(days).collect::<String>();
    let (action, label) = if *running { ("stop", "Stop") } else { ("start", "Start") };
    let (day, last) = (infected.len() - 1, infected.last().copied().unwrap_or_default() * 100.0);
    format!(
        "<style>
            svg {{ font-size: 12px; fill: currentColor }}
            path {{ stroke: currentColor; opacity: .15 }}
            polyline {{ fill: none; stroke: light-dark(#257de0, #338ced); stroke-width: 2 }}
        </style>
        <form method=post>
            <button name=do value={action}>{label}</button>
            <button name=do value=reset>Reset</button>
            <output>Day {day}: {last:.1}% infected</output>
        </form>
        <svg viewBox='0 0 640 230' role=img aria-label='Share of the population that is infected'>
            {axes}
            <polyline points='{line}'/>
        </svg>"
    )
}
