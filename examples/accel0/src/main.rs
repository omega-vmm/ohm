fn main() -> anyhow::Result<()> {
    chip_server::server::run::<accel0::Accel0Top>(env!("CARGO_BIN_NAME"))
}
