fn main() -> anyhow::Result<()> {
    vfio_user_chip::server::run::<accel0::Accel0Top>(env!("CARGO_BIN_NAME"))
}
