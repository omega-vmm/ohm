fn main() -> std::process::ExitCode {
    chip_server::main::<nvme0::Top>()
}
