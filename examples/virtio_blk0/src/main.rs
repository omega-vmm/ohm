fn main() -> anyhow::Result<()> {
    chip_server::server::run::<virtio_blk0::VirtioBlk0Top>(env!("CARGO_BIN_NAME"))
}
