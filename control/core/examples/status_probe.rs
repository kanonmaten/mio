//! Prints what the overview would show, without a window:
//! `cargo run -p mio-control-core --example status_probe`

use mio_control_core::platform;
use mio_control_core::probe;
use mio_control_core::status::Overview;

fn main() {
    let overview = probe::overview(8787, &Overview::default());
    println!("{overview:#?}");
    println!("Systemfältet: {:?} — {}", overview.tray_status(), overview.summary());
    // The platform's own names, since Windows calls these services something else than systemd does.
    let services = platform::service_control().read();
    println!("AI-gatewayen: {:?}", services.gateway);
    println!("Pianissimo: {:?}", services.transcription);
}
