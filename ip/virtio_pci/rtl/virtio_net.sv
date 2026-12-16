// virtio-net frames between NP queue pairs and an Ethernet port, receiveq
// and transmitq of pair p being queues 2 * p and 2 * p + 1 (virtio 1.4,
// 5.1.2): the queues of a function each, or a function's pairs. A transmit
// chain's frame, after its virtio_net_hdr, goes out on eth_tx_* with its
// pair on eth_tx_pair, as eth_tx_ready takes it; a frame from eth_rx_* goes
// to the next receive chain of pair eth_rx_pair behind a virtio_net_hdr with
// only num_buffers set. No transmit chain is taken while a frame goes out.
// Each pair holds one received frame: one that comes while it does is
// dropped, as are frames shorter than an Ethernet header, longer than 1514
// bytes, or too long for their receive chain. A frame each way may carry a
// switch's tag of TAG_LEN bytes ahead of it, which these lengths leave out.
//
// The transmit buffer and each pair's receive buffer are a beat to a word,
// a bank of spram for each DW lane: a frame goes out a DW at a time from
// the start of its buffer, and comes in a DW at a time after the place of
// its header, which the stream fills.
module virtio_net #(
    parameter int NP,
    parameter int TAG_LEN,
    parameter int DATA_W
) (
    input  logic                clk,
    input  logic                rst_n,
    input  logic [NP-1:0]       dev_reset,

    output logic [2*NP-1:0]     want,
    input  logic                chain,
    input  logic [15:0]         chain_queue,
    input  logic [31:0]         chain_rlen,
    input  logic [31:0]         chain_wlen,
    input  logic                op_ready,
    output logic                op_valid,
    output logic                op_write,
    output logic [31:0]         op_off,
    output logic [31:0]         op_len,
    output logic                fin,
    input  logic                op_done,
    input  logic                op_err,
    input  logic                rs_valid,
    input  logic [DATA_W-1:0]   rs_data,
    output logic                ws_valid,
    input  logic                ws_ready,
    output logic [DATA_W-1:0]   ws_data,

    input  logic                eth_rx_valid,
    input  logic                eth_rx_last,
    input  logic [2:0]          eth_rx_bytes,
    input  logic [31:0]         eth_rx_data,
    input  logic [2:0]          eth_rx_pair,
    output logic                eth_rx_ready,
    output logic                eth_tx_valid,
    output logic                eth_tx_last,
    output logic [2:0]          eth_tx_bytes,
    output logic [31:0]         eth_tx_data,
    output logic [2:0]          eth_tx_pair,
    input  logic                eth_tx_ready,

    output logic                busy
);

  localparam int RXQ       = 0;
  localparam int TXQ       = 1;
  localparam int HDR_LEN   = 12;  // struct virtio_net_hdr_mrg_rxbuf
  localparam int ETH_HLEN  = 14;
  localparam int MIN_LEN   = TAG_LEN + ETH_HLEN;
  localparam int MAX_LEN   = TAG_LEN + 1514;
  // A buffer's DWs: a received frame follows the place of its header.
  localparam int BUF_DWS   = (HDR_LEN + MAX_LEN + 3) / 4;
  localparam int DW_W      = $clog2(BUF_DWS);
  localparam int HDR_DWS   = HDR_LEN / 4;
  localparam int DWS       = DATA_W / 32;
  localparam int LD        = $clog2(DWS);
  localparam int WORDS     = (BUF_DWS + DWS - 1) / DWS;
  localparam int RAM_W     = $clog2(WORDS);
  localparam int PW        = NP > 1 ? $clog2(NP) : 1;

  typedef enum logic [1:0] {N_IDLE, N_TX, N_RX, N_FIN} state_t;

  state_t state_q;
  logic   issued_q;

  // The chain's pair and queue.
  logic [PW-1:0] cp;
  logic          tx_chain;

  assign cp       = PW'(chain_queue >> 1);
  assign tx_chain = chain_queue[0] == 1'(TXQ);

  logic             tx_full_q, tx_v_q;
  logic [PW-1:0]    tx_pair_q;
  logic [10:0]      tx_len_q;
  logic [RAM_W-1:0] tx_ptr_q;
  logic [DW_W-1:0]  tx_i_q, tx_sel_q, tx_dws;

  // Each pair's received frame; the frame coming in, rx_n_q bytes so far, is
  // pair rx_pair_q's, or dropped.
  logic [NP-1:0]    rx_full_q;
  logic [10:0]      rx_len_q[NP];
  logic             rx_mid_q, rx_drop_q, rx_long_q;
  logic [PW-1:0]    rx_pair_q;
  logic [11:0]      rx_n_q;
  logic [DW_W-1:0]  rx_ptr_q;

  for (genvar p = 0; p < NP; p++) begin : g_want
    assign want[2*p+RXQ] = rx_full_q[p];
    assign want[2*p+TXQ] = !tx_full_q;
  end

  logic [10:0] rx_len;
  logic [31:0] tx_len;
  logic        tx_ok, rx_fits;

  assign rx_len  = rx_len_q[cp];
  assign tx_len  = chain_rlen - 32'(HDR_LEN);
  assign tx_ok   = chain_rlen >= 32'(HDR_LEN + MIN_LEN) && tx_len <= 32'(MAX_LEN);
  assign rx_fits = chain_wlen >= 32'(rx_len) + 32'(HDR_LEN);

  assign op_valid = !issued_q && state_q inside {N_TX, N_RX};
  assign op_write = state_q == N_RX;
  assign op_off   = state_q == N_RX ? '0 : 32'(HDR_LEN);
  assign op_len   = state_q == N_RX ? 32'(rx_len) + 32'(HDR_LEN) : 32'(tx_len_q);
  assign fin      = state_q == N_FIN;

  // The receive chain's stream, a beat ahead of the virtqueue, its header
  // with num_buffers 1.
  logic [RAM_W-1:0]  src_q;
  logic [RAM_W:0]    src_left_q;
  logic              out_v_q, first_q, fetch;
  logic [DATA_W-1:0] rxb_rdata[NP], rx_word;

  assign fetch    = state_q == N_RX && issued_q && src_left_q != '0 && (!out_v_q || ws_ready);
  assign rx_word  = rxb_rdata[cp];
  assign ws_valid = out_v_q;
  assign ws_data  = first_q ? {rx_word[DATA_W-1:HDR_LEN*8], 32'h0001_0000, 64'd0} : rx_word;

  // A beat goes out once the one before it is taken: the buffer holds what
  // it read.
  logic              tx_send, txb_we, txb_re;
  logic [RAM_W-1:0]  txb_addr;
  logic [DATA_W-1:0] txb_rdata;

  assign tx_dws       = DW_W'((tx_len_q + 11'd3) >> 2);
  assign tx_send      = tx_full_q && tx_i_q != tx_dws && (!tx_v_q || eth_tx_ready);
  assign eth_tx_valid = tx_v_q;
  assign eth_tx_last  = tx_sel_q == tx_dws - 1'b1;
  assign eth_tx_bytes = eth_tx_last && tx_len_q[1:0] != '0 ? {1'b0, tx_len_q[1:0]} : 3'd4;
  assign eth_tx_data  = txb_rdata[32*tx_sel_q[LD-1:0]+:32];
  assign eth_tx_pair    = 3'(tx_pair_q);

  assign txb_we   = state_q == N_TX && rs_valid;
  assign txb_re   = tx_send;
  assign txb_addr = tx_full_q ? RAM_W'(tx_i_q >> LD) : tx_ptr_q;

  // A frame's pair is decided by its first beat.
  logic          rx_beat, rx_keep;
  logic [PW-1:0] rx_pair;
  logic [11:0]   rx_n;

  assign eth_rx_ready = 1'b1;
  assign rx_beat      = eth_rx_valid;
  assign rx_pair        = rx_mid_q ? rx_pair_q : PW'(eth_rx_pair);
  assign rx_keep      = rx_mid_q ? !rx_drop_q : !rx_full_q[rx_pair] && int'(eth_rx_pair) < NP;
  assign rx_n         = rx_n_q + 12'(eth_rx_bytes);
  assign busy         = tx_full_q || rx_beat;

  for (genvar i = 0; i < DWS; i++) begin : g_txb
    spram #(
        .WORDS(WORDS)
    ) u_txb (
        .clk,
        .we   (txb_we),
        .re   (txb_re),
        .addr (txb_addr),
        .wdata(rs_data[32*i+:32]),
        .rdata(txb_rdata[32*i+:32])
    );
  end

  for (genvar p = 0; p < NP; p++) begin : g_rxb
    logic             we, ours;
    logic [RAM_W-1:0] addr;

    assign ours = state_q == N_RX && cp == PW'(p);
    assign we   = rx_beat && rx_keep && rx_pair == PW'(p) && !rx_long_q &&
                  rx_n <= 12'(MAX_LEN);
    assign addr = ours ? src_q : RAM_W'(rx_ptr_q >> LD);

    for (genvar i = 0; i < DWS; i++) begin : g_lane
      spram #(
          .WORDS(WORDS)
      ) u_rxb (
          .clk,
          .we   (we && rx_ptr_q[LD-1:0] == LD'(i)),
          .re   (fetch && ours),
          .addr (addr),
          .wdata(eth_rx_data),
          .rdata(rxb_rdata[p][32*i+:32])
      );
    end
  end

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      state_q   <= N_IDLE;
      issued_q  <= 1'b0;
      out_v_q   <= 1'b0;
      tx_full_q <= 1'b0;
      tx_v_q    <= 1'b0;
      rx_full_q <= '0;
      rx_mid_q  <= 1'b0;
      rx_long_q <= 1'b0;
      rx_n_q    <= '0;
      rx_ptr_q  <= DW_W'(HDR_DWS);
    end else begin
      if (op_valid && op_ready) begin
        issued_q   <= 1'b1;
        tx_ptr_q   <= '0;
        src_q      <= '0;
        src_left_q <= (RAM_W+1)'((op_len + 32'(DATA_W / 8 - 1)) >> $clog2(DATA_W / 8));
      end
      if (op_done) issued_q <= 1'b0;
      if (txb_we) tx_ptr_q <= tx_ptr_q + 1'b1;
      if (fetch) begin
        first_q    <= src_q == '0;
        src_q      <= src_q + 1'b1;
        src_left_q <= src_left_q - 1'b1;
        out_v_q    <= 1'b1;
      end else if (ws_ready) begin
        out_v_q <= 1'b0;
      end

      if (tx_send) begin
        tx_v_q   <= 1'b1;
        tx_sel_q <= tx_i_q;
        tx_i_q   <= tx_i_q + 1'b1;
      end else if (eth_tx_ready) begin
        tx_v_q <= 1'b0;
      end
      if (eth_tx_valid && eth_tx_ready && eth_tx_last) tx_full_q <= 1'b0;

      if (rx_beat) begin
        rx_mid_q  <= !eth_rx_last;
        rx_pair_q   <= rx_pair;
        rx_drop_q <= !rx_keep;
        if (rx_keep && !rx_long_q && rx_n <= 12'(MAX_LEN)) rx_ptr_q <= rx_ptr_q + 1'b1;
        if (rx_n > 12'(MAX_LEN)) rx_long_q <= 1'b1;
        rx_n_q <= rx_n;
        if (eth_rx_last) begin
          if (rx_keep) begin
            rx_full_q[rx_pair] <= !rx_long_q && rx_n >= 12'(MIN_LEN) && rx_n <= 12'(MAX_LEN);
            rx_len_q[rx_pair]  <= rx_n[10:0];
          end
          rx_long_q <= 1'b0;
          rx_n_q    <= '0;
          rx_ptr_q  <= DW_W'(HDR_DWS);
        end
      end

      case (state_q)
        N_IDLE: begin
          out_v_q <= 1'b0;
          if (chain) begin
            if (tx_chain) begin
              tx_pair_q  <= cp;
              tx_len_q <= tx_len[10:0];
              state_q  <= tx_ok ? N_TX : N_FIN;
            end else if (!rx_fits) begin
              rx_full_q[cp] <= 1'b0;
              state_q       <= N_FIN;
            end else begin
              state_q <= N_RX;
            end
          end
        end

        N_TX: begin
          if (op_done) begin
            if (!op_err) begin
              tx_full_q <= 1'b1;
              tx_i_q    <= '0;
            end
            state_q <= N_FIN;
          end
        end

        N_RX: begin
          if (op_done) begin
            rx_full_q[cp] <= 1'b0;
            state_q       <= N_FIN;
          end
        end

        N_FIN: if (op_ready) state_q <= N_IDLE;
      endcase

      if (!chain && state_q != N_IDLE) begin
        state_q  <= N_IDLE;
        issued_q <= 1'b0;
      end
      for (int p = 0; p < NP; p++) if (dev_reset[p]) rx_full_q[p] <= 1'b0;
    end
  end

endmodule
