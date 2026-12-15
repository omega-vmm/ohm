use crate::Identity;
use std::path::Path;

#[derive(Clone, Copy, Debug, Default)]
#[expect(clippy::struct_excessive_bools, reason = "hardware signals")]
pub struct ChipIn {
    pub rst_n: bool,
    pub rx_valid: bool,
    pub rx_sop: bool,
    pub rx_eop: bool,
    pub rx_data: u32,
    pub tx_ready: bool,
    pub eth: EthIn,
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
#[expect(clippy::struct_excessive_bools, reason = "hardware signals")]
pub struct ChipOut {
    pub rx_ready: bool,
    pub tx_valid: bool,
    pub tx_sop: bool,
    pub tx_eop: bool,
    pub tx_data: u32,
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

/// With `eth`, the model also has `eth_rx_*` and `eth_tx_*` ports.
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

            fn cycle(&mut self, input: &$crate::chip::ChipIn) -> $crate::chip::ChipOut {
                self.rst_n = input.rst_n;
                self.rx_valid = input.rx_valid;
                self.rx_sop = input.rx_sop;
                self.rx_eop = input.rx_eop;
                self.rx_data = input.rx_data;
                self.tx_ready = input.tx_ready;
                ($eth_in)(&mut *self, &input.eth);
                self.eval();
                let output = $crate::chip::ChipOut {
                    rx_ready: self.rx_ready,
                    tx_valid: self.tx_valid,
                    tx_sop: self.tx_sop,
                    tx_eop: self.tx_eop,
                    tx_data: self.tx_data,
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
