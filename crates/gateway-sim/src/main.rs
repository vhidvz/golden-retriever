//! Runs the simulator standalone for manual work and the panel's WebDriver tests. The scenario
//! suite starts it in-process.
//!
//! `gateway-sim [--config <file>]` reads a JSON `SimConfig`; without it the simulator starts
//! with its empty default.

use gateway_sim::{Sim, SimConfig};

fn usage() -> ! {
    eprintln!("usage: gateway-sim [--config <file>]");
    std::process::exit(2);
}

#[tokio::main]
async fn main() {
    let mut config = SimConfig::default();
    let mut args = std::env::args().skip(1);
    while let Some(argument) = args.next() {
        if argument != "--config" {
            usage();
        }
        let Some(path) = args.next() else { usage() };
        let text = std::fs::read_to_string(&path).unwrap_or_else(|error| {
            eprintln!("could not read {path}: {error}");
            std::process::exit(2);
        });
        config = serde_json::from_str(&text).unwrap_or_else(|error| {
            eprintln!("{path} is not a simulator config: {error}");
            std::process::exit(2);
        });
    }
    let sim = Sim::start(config).await;
    println!("gateway-sim listening on {}", sim.base_url());
    println!("control endpoint: {}sim/control", sim.base_url());
    println!("test-only: it holds no credential, ships nowhere and is never a connection");
    std::future::pending::<()>().await;
}
