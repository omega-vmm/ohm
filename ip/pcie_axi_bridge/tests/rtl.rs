//! The bridge's suite on `pcie_axi_bridge`, in RTL.

type Ep = pcie_axi_bridge::Rtl<pcie_sim::testing::App>;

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
