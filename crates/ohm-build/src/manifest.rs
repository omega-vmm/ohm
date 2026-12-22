//! `[chip]` of a chip's `ohm.toml`: what it is, beyond its registers and
//! logic.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::fmt;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Manifest {
    /// The chip has an Ethernet port, `eth_*`.
    #[serde(default)]
    pub ethernet: bool,
    /// The guest's check of the chip: `e2e-guest`, for a chip of a standard
    /// class, `ohm-guest`, or a file of the chip's `guest/`, and their
    /// arguments.
    pub e2e: Option<Check>,
    /// The OS of link 0's guest.
    #[serde(default)]
    pub os: Os,
    /// The Kubernetes resource the chip's devices are offered as, by its
    /// device plugin: the pods that ask for it hold a device, and start
    /// again when the chip or its driver is swapped.
    pub resource: Option<String>,
    /// Constants of the chip that its RTL, its tests and its checks share:
    /// `<chip>_params_pkg` in SystemVerilog, `params` in Rust, and in a
    /// check an argument `{NAME}`.
    #[serde(default)]
    pub params: BTreeMap<String, Param>,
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
    /// The check of the guest on the link, which boots before link 0's.
    pub e2e: Option<Check>,
    /// The guest's OS.
    #[serde(default)]
    pub os: Os,
    pub pcie: Pcie,
}

/// A command the guest runs, and its arguments.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct Check(pub Vec<String>);

impl Check {
    /// The check with each argument `{NAME}` given the value of parameter
    /// `NAME`.
    #[must_use]
    pub fn with(&self, params: &BTreeMap<String, Param>) -> Self {
        let arg = |arg: &String| {
            let name = arg.strip_prefix('{').and_then(|a| a.strip_suffix('}'));
            match name.and_then(|n| params.get(n)) {
                Some(Param::Int(v)) => v.to_string(),
                Some(Param::Str(s)) => s.clone(),
                None => arg.clone(),
            }
        };
        Self(self.0.iter().map(arg).collect())
    }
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

/// As the guest's shell reads it.
impl fmt::Display for Check {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, arg) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(" ")?;
            }
            let plain = |c: char| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c);
            if !arg.is_empty() && arg.chars().all(plain) {
                f.write_str(arg)?;
            } else {
                write!(f, "'{}'", arg.replace('\'', r"'\''"))?;
            }
        }
        Ok(())
    }
}

/// The OS of a guest.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Os {
    /// The guest image's: Linux, busybox, `e2e-guest` and `ohm-guest`.
    #[default]
    Guest,
    /// Ubuntu's cloud image, with the out-of-tree drivers, `e2e-guest`
    /// and `ohm-guest` from a seed disk.
    Ubuntu,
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
    pub msix: Option<Msix>,
    pub sriov: Option<Sriov>,
    /// Address Translation Services in every function.
    #[serde(default)]
    pub ats: bool,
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
        if self.bar2 != 0 && (self.bar2 < 0x1000 || !self.bar2.is_power_of_two()) {
            return Err(format!(
                "bar2 = {:#x} is not a power of two of 4 KiB or more",
                self.bar2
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
    use super::{Check, Manifest, Param};

    #[test]
    fn checks_quote_what_the_shell_would_split() {
        let check = |args: &[&str]| Check(args.iter().map(|&a| a.to_owned()).collect()).to_string();
        assert_eq!(
            check(&["e2e-guest", "nvme", "--vfs", "2"]),
            "e2e-guest nvme --vfs 2"
        );
        assert_eq!(check(&["--model", "omega nvme0"]), "--model 'omega nvme0'");
        assert_eq!(check(&["it's", ""]), r"'it'\''s' ''");
    }

    fn manifest(params: &str) -> Manifest {
        let toml = format!(
            "params = {{ {params} }}\n[pcie]\nvendor-id = 1\ndevice-id = 2\nclass-code = 3\nbar0 = 0x1000\n"
        );
        toml::from_str(&toml).unwrap()
    }

    #[test]
    fn checks_take_parameters_by_name() {
        let m = manifest(r#"SERIAL = "0001", SECTORS = 2048"#);
        let check = Check(
            ["--serial", "{SERIAL}", "{SECTORS}", "{OTHER}", "x{SERIAL}"]
                .map(String::from)
                .to_vec(),
        );
        assert_eq!(
            check.with(&m.params).to_string(),
            "--serial 0001 2048 '{OTHER}' 'x{SERIAL}'"
        );
        assert_eq!(m.params["SECTORS"], Param::Int(2048));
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
}
