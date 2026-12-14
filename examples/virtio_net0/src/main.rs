fn main() -> anyhow::Result<()> {
    vfio_user_chip::server::run::<virtio_net0::VirtioNet0Top>(env!("CARGO_BIN_NAME"))
}
