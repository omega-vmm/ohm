//! `[chip]` of a chip's `ohm.toml`: what it is, beyond its registers and
//! logic.

use ohm_sim::config::{CAPS, PCIE_CAP, PCIE_CAP_MAX};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Manifest {
    /// The chip has an Ethernet port, `eth_*`.
    #[serde(default)]
    pub ethernet: bool,
    /// Constants of the chip that its RTL, its tests and its checks share:
    /// `<chip>_params_pkg` in SystemVerilog, `params` in Rust, and in a
    /// check an argument `{NAME}`.
    #[serde(default)]
    pub params: BTreeMap<String, Param>,
    /// The chip's other configurations, by name, such as one of the size it
    /// is to be made at.
    #[serde(default)]
    pub config: BTreeMap<String, Config>,
    /// What `ohm timing` holds the chip to.
    #[serde(default)]
    pub timing: Timing,
    /// Link 0's function.
    pub pcie: Pcie,
    /// The chip's other links, 1 and on in order of name, each a function
    /// on a hard IP of its own. A link's name prefixes its core's ports,
    /// and names `<name>.rdl`, its registers.
    #[serde(default)]
    pub link: BTreeMap<String, Link>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Link {
    pub pcie: Pcie,
}

/// The chip's timing, as `ohm timing` estimates it.
#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Timing {
    /// Its clock's period, in ps.
    pub clock_ps: u32,
    /// How much of it is kept back, for the clock's skew, variation and what
    /// is not known before layout.
    pub margin_ps: u32,
    /// The instances timed each by itself, as `u_esw.u_table`: without those
    /// within it that are listed too. None is the chip as one.
    pub blocks: Vec<String>,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            clock_ps: 1000,
            margin_ps: 100,
            blocks: Vec::new(),
        }
    }
}

/// A configuration of the chip: the parameters it has other values of.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Config {
    pub params: BTreeMap<String, Param>,
}

/// A constant of `[chip.params]`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum Param {
    Int(u64),
    /// Printable ASCII; in SystemVerilog a vector of its bytes, the first
    /// the most significant, as a string literal is.
    Str(String),
}

impl Manifest {
    /// Checks each configuration: its name, a directory's, and that it has
    /// parameters of `[chip.params]`, each of the same type.
    pub(crate) fn check_configs(&self) -> Result<(), String> {
        for (name, config) in &self.config {
            let valid = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_".contains(c);
            if name.is_empty() || !name.chars().all(valid) {
                return Err(format!(
                    "config.{name}: a name is lower case letters, digits, - and _"
                ));
            }
            for (param, value) in &config.params {
                let same = |p: &Param| std::mem::discriminant(p) == std::mem::discriminant(value);
                match self.params.get(param) {
                    Some(p) if same(p) => {}
                    Some(_) => {
                        return Err(format!(
                            "config.{name}: {param} is of another type in params"
                        ));
                    }
                    None => return Err(format!("config.{name}: no {param} in params")),
                }
            }
        }
        Ok(())
    }

    /// Gives the parameters the values of configuration `name`.
    pub(crate) fn configure(&mut self, name: &str) -> Result<(), String> {
        let config = self.config.get(name).ok_or_else(|| {
            let names: Vec<_> = self.config.keys().map(String::as_str).collect();
            match names[..] {
                [] => format!("no config {name}, nor any other"),
                _ => format!("no config {name}; there is {}", names.join(", ")),
            }
        })?;
        self.params.extend(config.params.clone());
        Ok(())
    }

    /// Checks that each parameter's name is a constant's in both
    /// languages, and each string ASCII.
    pub(crate) fn check_params(&self) -> Result<(), String> {
        for (name, param) in &self.params {
            let mut chars = name.chars();
            let upper = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_';
            if !chars.next().is_some_and(|c| c.is_ascii_uppercase()) || !chars.all(upper) {
                return Err(format!("params.{name}: name it in UPPER_SNAKE_CASE"));
            }
            if let Param::Str(s) = param
                && (s.is_empty() || !s.bytes().all(|b| (b' '..=b'~').contains(&b)))
            {
                return Err(format!(
                    "params.{name}: a string is printable ASCII, and not empty"
                ));
            }
        }
        Ok(())
    }
}

/// A PCI Express function of the chip, as its configuration space presents
/// it.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Pcie {
    pub vendor_id: u16,
    pub device_id: u16,
    #[serde(default)]
    pub revision_id: u8,
    pub class_code: u32,
    /// The Vendor ID if unset.
    pub subsystem_vendor_id: Option<u16>,
    /// The Device ID if unset.
    pub subsystem_id: Option<u16>,
    /// BAR0's size: the registers, then the MSI-X table.
    pub bar0: u64,
    /// The PF's 64-bit prefetchable BAR2, of memory the chip keeps.
    #[serde(default)]
    pub bar2: u64,
    /// A model's 64-bit prefetchable BAR1 and BAR3, in place of BAR2.
    #[serde(default)]
    pub bar1: u64,
    #[serde(default)]
    pub bar3: u64,
    pub msix: Option<Msix>,
    pub sriov: Option<Sriov>,
    /// Address Translation Services in every function.
    #[serde(default)]
    pub ats: bool,
    /// Where in configuration space the PCI Express capability is, for a
    /// driver that has its address; the others follow it.
    #[serde(default = "Pcie::default_pcie_cap")]
    pub pcie_cap: u16,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Msix {
    pub vectors: u32,
    /// Where in BAR0 the table is: a 4 KiB page after the registers.
    pub table_offset: u64,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Sriov {
    pub total_vfs: u32,
    pub vf_device_id: u16,
}

impl Pcie {
    const fn default_pcie_cap() -> u16 {
        PCIE_CAP
    }

    /// Where in configuration space the chip's own capabilities start.
    pub(crate) const fn caps_at(&self) -> u16 {
        self.pcie_cap + (CAPS - PCIE_CAP)
    }

    pub fn msix_vectors(&self) -> u32 {
        self.msix.map_or(0, |m| m.vectors)
    }

    pub fn total_vfs(&self) -> u32 {
        self.sriov.map_or(0, |s| s.total_vfs)
    }

    /// Checks what the hard IP can present, given registers `regs` bytes long.
    pub(crate) fn check(&self, regs: u64) -> Result<(), String> {
        let size = self.bar0;
        if size < 0x1000 || !size.is_power_of_two() {
            return Err(format!(
                "bar0 = {size:#x} is not a power of two of 4 KiB or more"
            ));
        }
        for (name, bar) in [
            ("bar1", self.bar1),
            ("bar2", self.bar2),
            ("bar3", self.bar3),
        ] {
            if bar != 0 && (bar < 0x1000 || !bar.is_power_of_two()) {
                return Err(format!(
                    "{name} = {bar:#x} is not a power of two of 4 KiB or more"
                ));
            }
        }
        if self.bar2 != 0 && (self.bar1 != 0 || self.bar3 != 0) {
            return Err("bar2 overlaps bar1 and bar3, which are 64-bit".into());
        }
        let cap = self.pcie_cap;
        if !cap.is_multiple_of(4) || !(PCIE_CAP..=PCIE_CAP_MAX).contains(&cap) {
            return Err(format!(
                "pcie-cap = {cap:#x} is not a multiple of 4 from {PCIE_CAP:#x} to {PCIE_CAP_MAX:#x}"
            ));
        }
        if regs > size {
            return Err(format!(
                "the registers ({regs:#x} bytes) do not fit in bar0 ({size:#x})"
            ));
        }
        if self.class_code >= 1 << 24 {
            return Err(format!(
                "class-code = {:#x} is wider than 24 bits",
                self.class_code
            ));
        }
        if let Some(Msix {
            vectors,
            table_offset: offset,
        }) = self.msix
        {
            if !(1..=32).contains(&vectors) {
                return Err(format!("msix.vectors = {vectors} is not 1 to 32"));
            }
            if offset % 0x1000 != 0 || offset + 0x1000 > size || offset < regs {
                return Err(format!(
                    "msix.table-offset = {offset:#x} is not a 4 KiB page of bar0 after the registers"
                ));
            }
        }
        if let Some(Sriov { total_vfs, .. }) = self.sriov
            && !(1..=7).contains(&total_vfs)
        {
            return Err(format!("sriov.total-vfs = {total_vfs} is not 1 to 7"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Manifest, Param};

    fn manifest(params: &str) -> Manifest {
        let toml = format!(
            "params = {{ {params} }}\n[pcie]\nvendor-id = 1\ndevice-id = 2\nclass-code = 3\nbar0 = 0x1000\n"
        );
        toml::from_str(&toml).unwrap()
    }

    #[test]
    fn parameters_are_constants_in_both_languages() {
        assert!(
            manifest(r#"QSIZE = 128, MODEL_2 = "a b""#)
                .check_params()
                .is_ok()
        );
        assert!(manifest("qsize = 128").check_params().is_err());
        assert!(manifest("_Q = 1").check_params().is_err());
        assert!(manifest(r#"S = """#).check_params().is_err());
        assert!(manifest(r#"S = "é""#).check_params().is_err());
    }

    #[test]
    fn the_capabilities_have_room() {
        let at = |cap: &str| {
            let toml =
                format!("vendor-id = 1\ndevice-id = 2\nclass-code = 3\nbar0 = 0x1000\n{cap}");
            let pcie: super::Pcie = toml::from_str(&toml).unwrap();
            pcie.check(0).map(|()| (pcie.pcie_cap, pcie.caps_at()))
        };
        assert_eq!(at(""), Ok((0x40, 0x90)));
        assert_eq!(at("pcie-cap = 0x60"), Ok((0x60, 0xb0)));
        assert_eq!(at("pcie-cap = 0xb0"), Ok((0xb0, 0x100)));
        for cap in ["0x3c", "0x62", "0xb4", "0xfffc"] {
            assert!(at(&format!("pcie-cap = {cap}")).is_err(), "{cap}");
        }
    }

    #[test]
    fn bar1_and_bar3_take_the_place_of_bar2() {
        let check = |bars: &str| {
            let toml =
                format!("vendor-id = 1\ndevice-id = 2\nclass-code = 3\nbar0 = 0x1000\n{bars}");
            toml::from_str::<super::Pcie>(&toml).unwrap().check(0)
        };
        assert!(check("bar1 = 0x10000000\nbar3 = 0x2000000").is_ok());
        assert!(check("bar2 = 0x1000").is_ok());
        assert!(check("bar1 = 0x1000\nbar2 = 0x1000").is_err());
        assert!(check("bar2 = 0x1000\nbar3 = 0x1000").is_err());
        assert!(check("bar3 = 0x1800").is_err());
    }

    #[test]
    fn a_configuration_has_other_values_of_the_parameters() {
        let of =
            |config: &str| manifest(&format!("A = 1, B = 2, S = \"s\" }}\nconfig = {{ {config}"));
        let mut m = of("full = { params = { B = 9 } }");
        assert!(m.check_configs().is_ok());
        assert!(m.configure("big").unwrap_err().contains("there is full"));
        m.configure("full").unwrap();
        assert_eq!(m.params["A"], Param::Int(1));
        assert_eq!(m.params["B"], Param::Int(9));
        for bad in [
            "full = { params = { C = 1 } }",
            "full = { params = { S = 1 } }",
            "\"../x\" = { params = {} }",
        ] {
            assert!(of(bad).check_configs().is_err(), "{bad}");
        }
    }
}
