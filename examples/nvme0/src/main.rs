fn main() -> anyhow::Result<()> {
    chip_server::server::run::<nvme0::Nvme0Top>(env!("CARGO_BIN_NAME"))
}
