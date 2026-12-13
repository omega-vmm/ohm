fn main() -> anyhow::Result<()> {
    pcie_bridge::server::run::<nvme0::Nvme0Top>(env!("CARGO_BIN_NAME"))
}
