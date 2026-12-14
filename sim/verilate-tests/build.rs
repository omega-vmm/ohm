fn main() {
    verilate::build(&[
        "omega:verilate_tests:widths",
        "omega:verilate_tests:counter",
    ]);
}
