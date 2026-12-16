use std::path::{Path, PathBuf};

use crate::BuildError;

/// A tool that `make fetch-cad venv` pins in a checkout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Verilator,
    Yosys,
    Fusesoc,
    Python,
    Peakrdl,
}

impl Tool {
    /// Its path in the checkout.
    pub const fn path(self) -> &'static str {
        match self {
            Self::Verilator => "build/bin/verilator",
            Self::Yosys => "build/oss-cad-suite/bin/yosys",
            Self::Fusesoc => ".venv/bin/fusesoc",
            Self::Python => ".venv/bin/python",
            Self::Peakrdl => ".venv/bin/peakrdl",
        }
    }

    /// The `make` target that sets it up.
    const fn target(self) -> &'static str {
        match self {
            Self::Verilator | Self::Yosys => "fetch-cad",
            Self::Fusesoc | Self::Python | Self::Peakrdl => "venv",
        }
    }

    /// The tool in the checkout at `root`, if it is set up there.
    pub fn find(self, root: &Path) -> Result<PathBuf, BuildError> {
        let tool = root.join(self.path());
        if !tool.exists() {
            return Err(BuildError::Missing {
                tool,
                setup: format!("make -C {} {}", root.display(), self.target()),
            });
        }
        Ok(tool)
    }
}
