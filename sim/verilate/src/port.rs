pub(crate) struct Port {
    pub name: String,
    pub input: bool,
    pub msb: u32,
    pub lsb: u32,
}

impl Port {
    pub(crate) const fn width(&self) -> u32 {
        self.msb - self.lsb + 1
    }

    pub(crate) fn words(&self) -> Option<u32> {
        (self.width() > 64).then(|| self.width().div_ceil(32))
    }
}

pub(crate) fn has_clock(ports: &[Port]) -> bool {
    ports
        .iter()
        .any(|p| p.name == "clk" && p.input && p.width() == 1)
}
