//! The bridge's suite on `ohm_sim::bridge::AxiBridge`, in Rust.

type Ep = ohm_sim::bridge::AxiBridge<ohm_sim::testing::App>;

#[path = "suite/ats.rs"]
mod ats;
#[path = "suite/endpoint.rs"]
mod endpoint;
#[path = "suite/flow.rs"]
mod flow;
#[path = "suite/functions.rs"]
mod functions;
#[path = "suite/sriov.rs"]
mod sriov;
