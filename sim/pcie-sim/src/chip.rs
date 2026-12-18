//! A chip as its `PCIe` hard IPs see it: on each link, the PG213 user
//! interface (see `axis`) and its configuration sideband; an Ethernet
//! port; and a clock request.

use crate::Identity;
use crate::axi::{Beat, MAX_DWS};
use crate::axis::Axis;
use crate::config::MAX_FNS;
use std::path::Path;

/// The links a chip may have, each to a hard IP of its own.
pub const MAX_LINKS: usize = 2;

#[derive(Clone, Copy, Debug, Default)]
pub struct ChipIn {
    pub links: [LinkIn; MAX_LINKS],
    pub eth: EthIn,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ChipOut {
    pub links: [LinkOut; MAX_LINKS],
    /// The chip has work in progress and needs its clock.
    pub clkreq: bool,
    pub eth: EthOut,
}

/// What a hard IP gives the chip.
#[derive(Clone, Copy, Debug, Default)]
pub struct LinkIn {
    /// The link's reset, which resets what the chip keeps for it.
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
}

/// What the chip gives a hard IP.
#[derive(Clone, Copy, Debug, Default)]
pub struct LinkOut {
    /// `m_axis_cq_tready`
    pub cq_tready: bool,
    /// `s_axis_cc_*`
    pub cc: Axis,
    /// `s_axis_rq_*`
    pub rq: Axis,
    /// `m_axis_rc_tready`
    pub rc_tready: bool,
    pub cfg: CfgOut,
}

/// The configuration status and requests the hard IP gives the user. Each
/// per-function bit or field is function n's at bit n, as `config`
/// numbers them.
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
    /// `cfg_max_payload` and `cfg_max_read_req`: the link's Max Payload
    /// Size and Max Read Request Size, encoded as in Device Control: 128 bytes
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
    /// `cfg_msix_table_size`: per function, the vectors its MSI-X
    /// capability offers, up to the configured ones; 0 for all of them.
    pub msix_table_size: [u8; MAX_FNS],
}

/// `cfg_msix_table_size` as a Verilated model packs it: 6 bits a function.
pub fn msix_table_sizes(packed: u64) -> [u8; MAX_FNS] {
    std::array::from_fn(|f| (packed >> (6 * f) & 0x3f) as u8)
}

/// An Ethernet port: frames as streams of beats.
///
/// The first byte is in bits 7:0, each beat carries `bytes` (1 to
/// `ETH_BEAT`) of them, and the last beat has `last`. The receive side has
/// a ready; the transmit side is always taken.
#[derive(Clone, Copy, Debug, Default)]
pub struct EthIn {
    pub rx_valid: bool,
    pub rx_last: bool,
    pub rx_bytes: u8,
    pub rx_data: Beat,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct EthOut {
    pub rx_ready: bool,
    pub tx_valid: bool,
    pub tx_last: bool,
    pub tx_bytes: u8,
    pub tx_data: Beat,
}

/// The bytes of an Ethernet port's beat.
pub const ETH_BEAT: usize = 4 * MAX_DWS;

pub trait Chip: std::fmt::Debug + Sized + 'static {
    /// Link 0's first PF.
    const IDENTITY: Identity;

    /// The PFs on each link.
    const LINKS: &'static [&'static [Identity]] = &[&[Self::IDENTITY]];

    const ETH: bool = false;

    /// The chip, dumping a VCD waveform to `trace`, with Verilog
    /// `plusargs` such as `+name=value`.
    fn new(trace: Option<&Path>, plusargs: &[&str]) -> Self;

    /// One clock cycle: the outputs before the edge, given `input`.
    fn cycle(&mut self, input: &ChipIn) -> ChipOut;

    fn flush_trace(&mut self) {}
}

/// Chip `C` as its link `N` shows it: a chip of one link, its others
/// reset with it, then up but idle.
#[derive(Debug)]
pub struct Link<C, const N: usize>(pub C);

impl<C: Chip, const N: usize> Chip for Link<C, N> {
    const IDENTITY: Identity = C::LINKS[N][0];
    const LINKS: &'static [&'static [Identity]] = &[C::LINKS[N]];
    const ETH: bool = C::ETH;

    fn new(trace: Option<&Path>, plusargs: &[&str]) -> Self {
        Self(C::new(trace, plusargs))
    }

    fn cycle(&mut self, input: &ChipIn) -> ChipOut {
        let mut links = [LinkIn {
            rst_n: input.links[0].rst_n,
            ..LinkIn::default()
        }; MAX_LINKS];
        links[N] = input.links[0];
        let out = self.0.cycle(&ChipIn {
            links,
            eth: input.eth,
        });
        let mut links = [LinkOut::default(); MAX_LINKS];
        links[0] = out.links[N];
        ChipOut { links, ..out }
    }

    fn flush_trace(&mut self) {
        self.0.flush_trace();
    }
}
