//! Prints what the overview would show, without a window:
//! `cargo run -p mio-control-core --example status_probe`

use mio_control_core::probe;
use mio_control_core::status::Overview;
use zbus::Connection;

fn main() {
    let overview = probe::overview(8787, &Overview::default());
    println!("{overview:#?}");
    println!("Systemfältet: {:?} — {}", overview.tray_status(), overview.summary());
    // zbus 6 has no blocking API: build the connection the same way `probe` reads it.
    if let Ok(connection) = zbus::block_on(Connection::system()) {
        println!("systemd-journald.service: {:?}", probe::unit_state(&connection, "systemd-journald.service"));
    }
}
