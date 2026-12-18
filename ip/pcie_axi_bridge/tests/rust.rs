//! The bridge's suite on `pcie_sim::bridge::AxiBridge`, in Rust.

type Ep = pcie_sim::bridge::AxiBridge<pcie_sim::testing::App>;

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
