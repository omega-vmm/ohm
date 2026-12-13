fn main() -> anyhow::Result<()> {
    pcie_bridge::server::run::<accel0::Accel0Top>(env!("CARGO_BIN_NAME"))
}
