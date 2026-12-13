fn main() -> anyhow::Result<()> {
    pcie_bridge::server::run::<virtio_net0::VirtioNet0Top>(env!("CARGO_BIN_NAME"))
}
