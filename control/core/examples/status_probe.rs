//! Prints what the overview would show, without a window:
//! `cargo run -p mio-control-core --example status_probe`

use mio_control_core::command::Unit;
use mio_control_core::platform;
use mio_control_core::probe;
use mio_control_core::status::Overview;

fn main() {
    let overview = probe::overview(8787, &Overview::default());
    println!("{overview:#?}");
    println!("Systemfältet: {:?} — {}", overview.tray_status(), overview.summary());
    let services = platform::service_control().read();
    println!("{}: {:?}", Unit::Gateway.name(), services.gateway);
    println!("{}: {:?}", Unit::Transcription.name(), services.transcription);
}
