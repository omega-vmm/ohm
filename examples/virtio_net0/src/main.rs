fn main() -> std::process::ExitCode {
    chip_server::main::<virtio_net0::Top>()
}
