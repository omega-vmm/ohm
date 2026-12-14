fn main() -> anyhow::Result<()> {
    vfio_user_chip::server::run::<nvme0::Nvme0Top>(env!("CARGO_BIN_NAME"))
}
