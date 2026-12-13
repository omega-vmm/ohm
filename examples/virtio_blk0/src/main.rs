fn main() -> anyhow::Result<()> {
    pcie_bridge::server::run::<virtio_blk0::VirtioBlk0Top>(env!("CARGO_BIN_NAME"))
}
