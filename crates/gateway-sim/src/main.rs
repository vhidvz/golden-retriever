//! Runs the simulator standalone for manual work. The scenario suite starts it in-process.

use gateway_sim::{Sim, SimConfig};

#[tokio::main]
async fn main() {
    let sim = Sim::start(SimConfig::default()).await;
    println!("gateway-sim listening on {}", sim.base_url());
    println!("control endpoint: {}sim/control", sim.base_url());
    println!("test-only: it holds no credential, ships nowhere and is never a connection");
    std::future::pending::<()>().await;
}
