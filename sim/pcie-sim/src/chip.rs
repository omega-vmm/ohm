//! A chip as the `PCIe` hard IP sees it: the PG213 user interface (see
//! `axis`) and its configuration sideband, an Ethernet port, and a clock
//! request.

use crate::Identity;
use crate::axis::Axis;
use std::path::Path;

#[derive(Clone, Copy, Debug, Default)]
pub struct ChipIn {
    pub rst_n: bool,
    /// `m_axis_cq_*`
    pub cq: Axis,
    /// `s_axis_cc_tready`
    pub cc_tready: bool,
    /// `s_axis_rq_tready`
    pub rq_tready: bool,
    /// `m_axis_rc_*`
    pub rc: Axis,
    pub cfg: CfgIn,
    pub eth: EthIn,
}

/// The configuration status and requests the hard IP gives the user. Each
/// per-function bit or field is function n's at bit n: the PF, then its
/// VFs.
#[derive(Clone, Copy, Debug, Default)]
pub struct CfgIn {
    /// `cfg_function_status`: per function, 4 bits: I/O Space Enable,
    /// Memory Space Enable, Bus Master Enable, Interrupt Disable.
    pub function_status: u32,
    /// `cfg_vf_enable`: each VF that SR-IOV enables.
    pub vf_enable: u8,
    /// `cfg_flr_in_process`: an FLR waits for the user's `cfg_flr_done`.
    pub flr_in_process: u8,
    /// `cfg_ats_control_enable`: ATS Enable of each function.
    pub ats_control_enable: u8,
    /// `cfg_max_payload` and `cfg_max_read_req`: the PF's Max Payload Size
    /// and Max Read Request Size, encoded as in Device Control: 128 bytes
    /// shifted left by each.
    pub max_payload: u8,
    pub max_read_req: u8,
    /// `cfg_ext_*`: an access to the configuration registers the user
    /// keeps; a read is answered with `cfg_ext_read_data_valid`.
    pub ext_read_received: bool,
    pub ext_write_received: bool,
    pub ext_register_number: u16,
    pub ext_function_number: u8,
    pub ext_write_data: u32,
    pub ext_write_byte_enable: u8,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CfgOut {
    /// `cfg_flr_done`
    pub flr_done: u8,
    /// `cfg_interrupt_msix_int`: makes MSI-X vector
    /// `cfg_interrupt_msix_data` of function
    /// `cfg_interrupt_msi_function_number` pending, from the table the hard
    /// IP keeps (MSI-X internal mode).
    pub interrupt_msix_int: bool,
    pub interrupt_msi_function_number: u8,
    pub interrupt_msix_data: u32,
    pub ext_read_data: u32,
    pub ext_read_data_valid: bool,
    /// `cfg_msix_table_size`: per function, 6 bits, the vectors its MSI-X
    /// capability offers, up to the configured ones; 0 for all of them.
    pub msix_table_size: u64,
}

/// An Ethernet port: frames as streams of DWs.
///
/// The first byte is in bits 7:0, each DW carries `bytes` (1 to 4) of them,
/// and the last DW has `last`. The receive side has a ready; the transmit
/// side is always taken.
#[derive(Clone, Copy, Debug, Default)]
pub struct EthIn {
    pub rx_valid: bool,
    pub rx_last: bool,
    pub rx_bytes: u8,
    pub rx_data: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct EthOut {
    pub rx_ready: bool,
    pub tx_valid: bool,
    pub tx_last: bool,
    pub tx_bytes: u8,
    pub tx_data: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ChipOut {
    /// `m_axis_cq_tready`
    pub cq_tready: bool,
    /// `s_axis_cc_*`
    pub cc: Axis,
    /// `s_axis_rq_*`
    pub rq: Axis,
    /// `m_axis_rc_tready`
    pub rc_tready: bool,
    pub cfg: CfgOut,
    /// The chip has work in progress and needs its clock.
    pub clkreq: bool,
    pub eth: EthOut,
}

pub trait Chip: std::fmt::Debug + Sized + 'static {
    const IDENTITY: Identity;

    const ETH: bool = false;

    /// The chip, dumping a VCD waveform to `trace`, with Verilog
    /// `plusargs` such as `+name=value`.
    fn new(trace: Option<&Path>, plusargs: &[&str]) -> Self;

    /// One clock cycle: the outputs before the edge, given `input`.
    fn cycle(&mut self, input: &ChipIn) -> ChipOut;

    fn flush_trace(&mut self) {}
}

/// A `tuser` wider than 64 bits, as a Verilated model has it.
pub const fn words(v: u128) -> [u32; 3] {
    [v as u32, (v >> 32) as u32, (v >> 64) as u32]
}

/// Implements `Chip` for a Verilated model with the ports `ChipIn` and
/// `ChipOut` name, Ethernet's too with `eth`.
#[macro_export]
macro_rules! impl_chip {
    ($model:ty, $id:expr) => {
        $crate::impl_chip!(@impl $model, $id, false, |_m, _i| {}, |_m| ::std::default::Default::default());
    };
    ($model:ty, $id:expr, eth) => {
        $crate::impl_chip!(@impl $model, $id, true,
            |m: &mut $model, i: &$crate::chip::EthIn| {
                m.eth_rx_valid = i.rx_valid;
                m.eth_rx_last = i.rx_last;
                m.eth_rx_bytes = i.rx_bytes;
                m.eth_rx_data = i.rx_data;
            },
            |m: &$model| $crate::chip::EthOut {
                rx_ready: m.eth_rx_ready,
                tx_valid: m.eth_tx_valid,
                tx_last: m.eth_tx_last,
                tx_bytes: m.eth_tx_bytes,
                tx_data: m.eth_tx_data,
            });
    };
    (@impl $model:ty, $id:expr, $eth:expr, $eth_in:expr, $eth_out:expr) => {
        impl $crate::chip::Chip for $model {
            const IDENTITY: $crate::Identity = $id;
            const ETH: bool = $eth;

            fn new(trace: ::std::option::Option<&::std::path::Path>, plusargs: &[&str]) -> Self {
                <$model>::new(trace, plusargs)
            }

            fn cycle(&mut self, i: &$crate::chip::ChipIn) -> $crate::chip::ChipOut {
                use $crate::chip::words;
                self.rst_n = i.rst_n;
                self.m_axis_cq_tvalid = i.cq.tvalid;
                self.m_axis_cq_tdata = i.cq.tdata;
                self.m_axis_cq_tkeep = i.cq.tkeep;
                self.m_axis_cq_tlast = i.cq.tlast;
                self.m_axis_cq_tuser = words(i.cq.tuser);
                self.s_axis_cc_tready = i.cc_tready;
                self.s_axis_rq_tready = i.rq_tready;
                self.m_axis_rc_tvalid = i.rc.tvalid;
                self.m_axis_rc_tdata = i.rc.tdata;
                self.m_axis_rc_tkeep = i.rc.tkeep;
                self.m_axis_rc_tlast = i.rc.tlast;
                self.m_axis_rc_tuser = words(i.rc.tuser);
                self.cfg_function_status = i.cfg.function_status;
                self.cfg_vf_enable = i.cfg.vf_enable;
                self.cfg_flr_in_process = i.cfg.flr_in_process;
                self.cfg_ats_control_enable = i.cfg.ats_control_enable;
                self.cfg_max_payload = i.cfg.max_payload;
                self.cfg_max_read_req = i.cfg.max_read_req;
                self.cfg_ext_read_received = i.cfg.ext_read_received;
                self.cfg_ext_write_received = i.cfg.ext_write_received;
                self.cfg_ext_register_number = i.cfg.ext_register_number;
                self.cfg_ext_function_number = i.cfg.ext_function_number;
                self.cfg_ext_write_data = i.cfg.ext_write_data;
                self.cfg_ext_write_byte_enable = i.cfg.ext_write_byte_enable;
                ($eth_in)(&mut *self, &i.eth);
                self.eval();
                let output = $crate::chip::ChipOut {
                    cq_tready: self.m_axis_cq_tready,
                    cc: $crate::axis::Axis {
                        tvalid: self.s_axis_cc_tvalid,
                        tdata: self.s_axis_cc_tdata,
                        tkeep: self.s_axis_cc_tkeep,
                        tlast: self.s_axis_cc_tlast,
                        tuser: u128::from(self.s_axis_cc_tuser),
                    },
                    rq: $crate::axis::Axis {
                        tvalid: self.s_axis_rq_tvalid,
                        tdata: self.s_axis_rq_tdata,
                        tkeep: self.s_axis_rq_tkeep,
                        tlast: self.s_axis_rq_tlast,
                        tuser: u128::from(self.s_axis_rq_tuser),
                    },
                    rc_tready: self.m_axis_rc_tready,
                    cfg: $crate::chip::CfgOut {
                        flr_done: self.cfg_flr_done,
                        interrupt_msix_int: self.cfg_interrupt_msix_int,
                        interrupt_msi_function_number: self.cfg_interrupt_msi_function_number,
                        interrupt_msix_data: self.cfg_interrupt_msix_data,
                        ext_read_data: self.cfg_ext_read_data,
                        ext_read_data_valid: self.cfg_ext_read_data_valid,
                        msix_table_size: self.cfg_msix_table_size,
                    },
                    clkreq: self.clkreq,
                    eth: ($eth_out)(&*self),
                };
                self.tick();
                output
            }

            fn flush_trace(&mut self) {
                <$model>::flush_trace(self)
            }
        }
    };
}
