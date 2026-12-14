fn main() -> anyhow::Result<()> {
    vfio_user_chip::server::run::<virtio_blk0::VirtioBlk0Top>(env!("CARGO_BIN_NAME"))
}
