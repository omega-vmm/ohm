//! The bridge's suite on `ohm_sim::transaction::TransactionBridge`, in Rust without a clock.

type Ep = ohm_sim::transaction::TransactionBridge<ohm_test::App>;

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
