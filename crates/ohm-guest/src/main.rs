//! `ohm-guest TEST`: the guest's checks of devices of this repository's
//! own: a chip of no standard class, through its driver, and `p2p`, of two
//! chips. And `ohm-guest
//! agent`, which starts a guest's agent, and `ohm-guest registry`, the host's
//! registry in a guest on Ubuntu.

#[cfg(target_os = "linux")]
mod accel;
#[cfg(target_os = "linux")]
mod agent;
#[cfg(target_os = "linux")]
mod cli;
#[cfg(target_os = "linux")]
mod p2p;
#[cfg(target_os = "linux")]
mod registry;

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    cli::main()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    panic!("a Linux guest runs this: ohm builds it for one");
}
