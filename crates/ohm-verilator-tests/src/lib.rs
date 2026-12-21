ohm_verilator::include_model!(widths);
ohm_verilator::include_model!(counter);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_width_round_trips() {
        let mut m = Widths::new(None, &[]);
        m.b1_i = true;
        m.b8_i = 0xff;
        m.b16_i = 0x1234;
        m.b32_i = 0xffff_ffff;
        m.b64_i = 0xffff_ffff;
        m.b100_i = [u32::MAX, u32::MAX, 0, 0];
        m.lsb4_i = 0x7f;
        m.r#in = true;
        m.eval();
        assert!(!m.b1_o);
        assert_eq!(m.b8_o, 0);
        assert_eq!(m.b16_o, 0x1235);
        assert_eq!(m.b32_o, 0);
        assert_eq!(m.b64_o, 0x1_0000_0000);
        assert_eq!(m.b100_o, [0, 0, 1, 0]);
        assert_eq!(m.lsb4_o, 0x80);
        assert!(!m.r#as);

        m.b100_i = [u32::MAX, u32::MAX, u32::MAX, 0xf];
        m.eval();
        assert_eq!(m.b100_o, [0; 4]);
    }

    #[test]
    fn tick_clocks_the_model() {
        let mut m = Counter::new(None, &[]);
        m.tick();
        m.rst_n = true;
        m.en = true;
        for _ in 0..3 {
            m.tick();
        }
        assert_eq!(m.count, 3);
        m.en = false;
        m.tick();
        assert_eq!(m.count, 3);
    }

    #[test]
    fn plusargs_reach_their_own_model() {
        let mut a = Counter::new(None, &["+step=3"]);
        let b = Counter::new(None, &[]);
        a.eval();
        assert_eq!((a.step, b.step), (3, 1));
    }

    #[test]
    fn models_are_independent() {
        let mut a = Counter::new(None, &[]);
        let mut b = Counter::new(None, &[]);
        for m in [&mut a, &mut b] {
            m.tick();
            m.rst_n = true;
        }
        a.en = true;
        a.tick();
        b.tick();
        assert_eq!((a.count, b.count), (1, 0));
    }

    #[test]
    fn finish_reaches_its_own_model() {
        let mut a = Counter::new(None, &[]);
        let b = Counter::new(None, &[]); // constructed last: the thread's context
        a.finish = true;
        a.tick();
        assert!(a.finished());
        assert!(!b.finished());
    }

    #[test]
    fn trace_records_a_waveform() {
        let path = std::env::temp_dir().join(format!("counter-{}.vcd", std::process::id()));
        let mut m = Counter::new(Some(&path), &[]);
        m.tick();
        m.flush_trace();
        let vcd = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(vcd.contains("$var wire 8") && vcd.contains("count"));
    }
}
