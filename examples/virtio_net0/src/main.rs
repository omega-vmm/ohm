fn main() -> anyhow::Result<()> {
    chip_server::server::run::<virtio_net0::VirtioNet0Top>(env!("CARGO_BIN_NAME"))
}
