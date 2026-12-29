//! A chart of the compute of the largest training run, by an assumption about its growth.
//!
//! ```html
//! <script type="module" src="/locket-app.js"></script>
//! <locket-app src="/forecast.js">Shown while there is no chart.</locket-app>
//! ```

use http::{Response, header::CONTENT_TYPE};
use serde::Deserialize;
use wasip3::{
    exports::http::handler::Guest,
    http::types::{self, ErrorCode},
    http_compat::{http_from_wasi_request, http_into_wasi_response},
};

struct Forecast;

wasip3::http::service::export!(Forecast);

/// The fields of the form.
#[derive(Deserialize)]
struct Assumptions {
    /// The factor by which the compute grows in a year.
    growth: f64,
}

impl Guest for Forecast {
    async fn handle(request: types::Request) -> Result<types::Response, ErrorCode> {
        let request = http_from_wasi_request(request)?;
        let fields = serde_urlencoded::from_str(request.uri().query().unwrap_or_default());
        let document = document(&fields.unwrap_or(Assumptions { growth: 4.0 }));
        let mut response = Response::new(document);
        let html = "text/html; charset=utf-8".parse().expect("a header");
        response.headers_mut().insert(CONTENT_TYPE, html);
        http_into_wasi_response(response)
    }
}

fn document(&Assumptions { growth }: &Assumptions) -> String {
    // The common logarithm of the compute in FLOP, from 5e26 in 2025 on.
    let compute = |years: f64| 26.7 + years * growth.log10();
    let x = |years: f64| 48.0 + years * 100.0;
    let y = |log: f64| 280.0 - (log - 26.0) * 32.0;
    let powers = (26..=34).step_by(2).map(|power| {
        let y = y(power.into());
        format!("<path d='M48 {y}H548'/><text x=40 y={y} dy=4 text-anchor=end>1e{power}</text>")
    });
    let years = (0..=5).map(|it| {
        format!("<text x={} y=300 text-anchor=middle>{}</text>", x(it.into()), 2025 + it)
    });
    let axes = powers.chain(years).collect::<String>();
    let (start, end) = (y(compute(0.0)), y(compute(5.0)));
    let last = 10_f64.powf(compute(5.0));
    format!(
        "<style>
            :host button {{ display: none }}
            svg {{ font-size: 12px; fill: currentColor }}
            path {{ stroke: currentColor; opacity: .15 }}
            line {{ stroke: light-dark(#257de0, #338ced); stroke-width: 2 }}
        </style>
        <form>
            <label>Growth per year
                <input type=range name=growth min=1 max=10 step=0.1 value={growth}>
            </label>
            <output>{growth:.1}×</output>
            <button>Show</button>
        </form>
        <svg viewBox='0 0 640 310' role=img aria-label='Projected training compute in FLOP'>
            {axes}
            <line x1={} y1={start} x2={} y2={end} />
            <text x=554 y={end} dy=4>{last:.0e} FLOP</text>
        </svg>",
        x(0.0),
        x(5.0),
    )
}
