// virtio-net frames between NP queue pairs and an Ethernet port, receiveq
// and transmitq of pair p being queues 2 * p and 2 * p + 1 of the engine
// (virtio_vq; virtio 1.4, 5.1.2): the queues of a function each, or a
// function's pairs.
//
// A transmit chain's frame, after its virtio_net_hdr, goes out on eth_tx_*
// with its pair on eth_tx_pair, as eth_tx_ready takes it. Chains are taken
// while the transmit buffer, of TX_BEATS beats and all the pairs', has room
// for a frame of any length, which each then takes only its own length of; so
// many are read at once, and go out whole, in the order they were taken.
//
// A frame from eth_rx_* goes to the next receive chain of pair eth_rx_pair
// behind a virtio_net_hdr with only num_buffers set. Each pair has room for
// RX_FRAMES received frames, and eth_rx_room while it has some: one that
// comes while it has none is dropped, as are frames shorter than an Ethernet
// header, longer than 1514 bytes, or too long for their receive chain.
// eth_rx_abort, the reset of what sends on eth_rx_*, drops the frame coming
// in, whose end will not come; a frame that comes in during rst_n is dropped
// to its end, which may come after.
//
// With TAG, a frame each way has a DW ahead of it, a switch's tag, on
// eth_*_tag throughout, which these lengths leave out.
//
// The buffers are a beat to a word. A frame starts DWs into its first word,
// after its header and tag, so the DWs of a beat below that offset are in the
// word after, and each buffer is two RAMs, either side of it.
module virtio_net
  import virtio_pkg::*;
#(
    parameter int NP,
    parameter bit TAG,
    parameter int DATA_W,
    parameter int TX_BEATS,
    parameter int RX_FRAMES
) (
    input  logic                         clk,
    input  logic                         rst_n,
    input  logic [NP-1:0]                dev_reset,

    output logic [2*NP-1:0]              want,
    input  logic                         chain_valid,
    input  chain_t                       chain,
    output logic                         r_op_valid,
    input  logic                         r_op_ready,
    output op_t                          r_op,
    input  logic                         rs_valid,
    input  logic [DATA_W-1:0]            rs_data,
    input  logic                         rs_end,
    input  logic                         rs_err,
    output logic                         w_op_valid,
    input  logic                         w_op_ready,
    output op_t                          w_op,
    output logic                         ws_valid,
    input  logic                         ws_ready,
    output logic [DATA_W-1:0]            ws_data,

    input  logic                         eth_rx_abort,
    input  logic                         eth_rx_valid,
    input  logic                         eth_rx_last,
    input  logic [$clog2(DATA_W/8):0]    eth_rx_bytes,
    input  logic [DATA_W-1:0]            eth_rx_data,
    input  logic [2:0]                   eth_rx_pair,
    input  logic [31:0]                  eth_rx_tag,
    output logic                         eth_rx_ready,
    output logic [NP-1:0]                eth_rx_room,
    output logic                         eth_tx_valid,
    output logic                         eth_tx_last,
    output logic [$clog2(DATA_W/8):0]    eth_tx_bytes,
    output logic [DATA_W-1:0]            eth_tx_data,
    output logic [2:0]                   eth_tx_pair,
    output logic [31:0]                  eth_tx_tag,
    input  logic                         eth_tx_ready,

    output logic                         busy
);

  localparam int RXQ      = 0;
  localparam int TXQ      = 1;
  localparam int HDR_LEN  = 12;  // struct virtio_net_hdr_mrg_rxbuf
  localparam int TAG_LEN  = TAG ? 4 : 0;
  localparam int ETH_HLEN = 14;
  localparam int MAX_LEN  = 1514;
  localparam int BEAT     = DATA_W / 8;
  localparam int LB       = $clog2(BEAT);
  localparam int BW       = LB + 1;
  localparam int PW       = NP > 1 ? $clog2(NP) : 1;
  // The bytes of its first word a frame starts after: received, its header
  // and tag; sent, its tag.
  localparam int RX_OFF   = HDR_LEN + TAG_LEN;
  localparam int TX_OFF   = TAG_LEN;
  // The words of the longest frame.
  localparam int RX_WORDS = (RX_OFF + MAX_LEN + BEAT - 1) / BEAT;
  localparam int TX_WORDS = (TX_OFF + MAX_LEN + BEAT - 1) / BEAT;
  localparam int RKW      = $clog2(RX_WORDS + 1);
  localparam int TAW      = $clog2(TX_BEATS);
  localparam int TFRAMES  = TX_BEATS / 8;
  localparam int FW       = RX_FRAMES > 1 ? $clog2(RX_FRAMES) : 1;

  if (TX_BEATS < 2 * TX_WORDS || TX_BEATS != 1 << TAW) begin : g_check_tx
    $error("TX_BEATS is a power of two of two frames' beats, not %0d", TX_BEATS);
  end
  if (RX_FRAMES != 1 << $clog2(RX_FRAMES)) begin : g_check_rx
    $error("RX_FRAMES is a power of two, not %0d", RX_FRAMES);
  end

  logic [PW-1:0] cp;
  logic          is_tx, tx_chain, rx_chain;

  assign cp       = chain.at.qid[1+:PW];
  assign is_tx    = chain.at.qid[0] == 1'(TXQ);
  assign tx_chain = chain_valid && is_tx;
  assign rx_chain = chain_valid && !is_tx;

  // Transmit: each frame's place in the buffer, whose words after another's
  // it takes with its chain, and lets go as it goes out; asked, then come.
  typedef struct packed {
    logic [TAW:0]  words;
    logic [10:0]   len;
    logic [PW-1:0] pair;
    logic          ok;
  } asked_t;

  typedef struct packed {
    asked_t         is;
    logic [TAW-1:0] last;  // its last beat's number
    logic [31:0]    tag;
  } come_t;

  localparam int NW = $clog2(TFRAMES + 1);

  logic          tx_room, tx_ok, come_v;
  logic [31:0]   tx_len;
  asked_t        tx_new, asked;
  come_t         come;
  logic [NW:0]   tx_n_q;
  logic [TAW:0]  tx_free_q, tx_take_q, tx_give_q;
  logic          tx_come, tx_pop;

  assign tx_len  = chain.rlen - 32'(HDR_LEN + TAG_LEN);
  assign tx_ok   = chain.rlen >= 32'(HDR_LEN + TAG_LEN + ETH_HLEN) &&
                   chain.rlen <= 32'(HDR_LEN + TAG_LEN + MAX_LEN);
  assign tx_room = tx_free_q >= (TAW+1)'(TX_WORDS) && tx_n_q != (NW+1)'(TFRAMES) && !r_op_valid;
  assign tx_new = '{
      words: tx_ok ? (TAW+1)'((chain.rlen[10:0] + 11'(BEAT - 1 - HDR_LEN)) >> LB) : '0,
      len:   tx_len[10:0],
      pair:  cp,
      ok:    tx_ok
  };

  fifo_out #(
      .T    (asked_t),
      .DEPTH(TFRAMES)
  ) u_asked (
      .clk, .rst_n,
      .push (tx_chain),
      .wdata(tx_new),
      .pop  (rs_end),
      /* verilator lint_off PINCONNECTEMPTY */
      .valid(),
      /* verilator lint_on PINCONNECTEMPTY */
      .head (asked)
  );

  logic [TAW-1:0] in_base_q, in_n_q, out_base_q;
  logic [31:0]    in_tag_q;

  assign tx_come = rs_end;

  fifo_out #(
      .T    (come_t),
      .DEPTH(TFRAMES)
  ) u_come (
      .clk, .rst_n,
      .push (tx_come),
      .wdata({asked.words, asked.len, asked.pair, asked.ok && !rs_err,
              TAW'((asked.len - 11'd1) >> LB), in_n_q == '0 ? rs_data[31:0] : in_tag_q}),
      .pop  (tx_pop),
      .valid(come_v),
      .head (come)
  );

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      r_op_valid <= 1'b0;
      in_base_q  <= '0;
      in_n_q     <= '0;
      tx_n_q     <= '0;
      tx_free_q  <= (TAW+1)'(TX_BEATS);
      tx_take_q  <= '0;
      tx_give_q  <= '0;
    end else begin
      if (r_op_ready) r_op_valid <= 1'b0;
      if (tx_chain) begin
        r_op_valid <= 1'b1;
        r_op       <= '{
            at:   chain.at,
            off:  32'(HDR_LEN),
            len:  tx_ok ? 32'(TAG_LEN) + tx_len : '0,
            fin:  1'b1,
            used: '0
        };
      end
      if (rs_valid) begin
        in_n_q <= in_n_q + 1'b1;
        if (in_n_q == '0) in_tag_q <= rs_data[31:0];
      end
      if (rs_end) begin
        in_n_q    <= '0;
        in_base_q <= in_base_q + asked.words[TAW-1:0];
      end
      tx_n_q    <= tx_n_q + (NW+1)'(tx_chain) - (NW+1)'(tx_pop);
      // A chain's words go a cycle late: r_op_valid holds tx_room meanwhile.
      tx_take_q <= tx_chain ? tx_new.words : '0;
      tx_give_q <= tx_pop ? come.is.words : '0;
      tx_free_q <= tx_free_q - tx_take_q + tx_give_q;
    end
  end

  // A beat goes out once the one before it is taken: the buffer holds what
  // it read.
  logic              tx_send, tx_last, tx_v_q;
  logic [TAW-1:0]    out_n_q, out_addr;
  logic [DATA_W-1:0] txb_rdata;

  assign tx_send  = come_v && come.is.ok && (!tx_v_q || eth_tx_ready);
  assign tx_last  = out_n_q == come.last;
  assign tx_pop   = come_v && (!come.is.ok || (tx_send && tx_last));
  assign out_addr = out_base_q + out_n_q;

  assign eth_tx_valid = tx_v_q;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      tx_v_q     <= 1'b0;
      out_base_q <= '0;
      out_n_q    <= '0;
    end else begin
      if (tx_send) begin
        tx_v_q       <= 1'b1;
        eth_tx_last  <= tx_last;
        eth_tx_bytes <= tx_last && come.is.len[LB-1:0] != '0 ? BW'(come.is.len[LB-1:0]) : BW'(BEAT);
        eth_tx_pair  <= 3'(come.is.pair);
        eth_tx_tag   <= come.tag;
        out_n_q      <= out_n_q + 1'b1;
      end else if (eth_tx_ready) begin
        tx_v_q <= 1'b0;
      end
      if (tx_pop) begin
        out_n_q    <= '0;
        out_base_q <= out_base_q + come.is.words[TAW-1:0];
      end
    end
  end

  virtio_split_ram #(
      .WORDS (TX_BEATS),
      .DATA_W(DATA_W),
      .OFF   (TX_OFF)
  ) u_txb (
      .clk,
      .we     (rs_valid),
      .waddr_l(in_base_q + in_n_q),
      .waddr_h(in_base_q + in_n_q),
      .wdata  (rs_data),
      .re     (tx_send),
      .raddr_l(out_addr + TAW'(TX_OFF != 0)),
      .raddr_h(out_addr),
      .rdata  (txb_rdata)
  );

  if (TX_OFF == 0) begin : g_tx_whole
    assign eth_tx_data = txb_rdata;
  end else begin : g_tx_turned
    assign eth_tx_data = {txb_rdata[0+:8*TX_OFF], txb_rdata[DATA_W-1:8*TX_OFF]};
  end

  // Receive: each pair's frames, in places in turn; rx_n_q[p] taken up, a
  // frame for a chain at the first of them, rx_new_q[p] still without one.
  // The frame coming in, rx_bytes_q bytes so far, its beat rx_k_q next, is pair
  // rx_pair_q's, or dropped: it may have rx_left_q bytes more, and is to have
  // rx_need_q. Its length and tag are kept the cycle after it is in; no chain
  // comes for it before then, being three cycles after want, and rx_next_q[p],
  // the length of p's next with what goes ahead of it, is right by then too.
  logic [FW:0]    rx_n_q[NP], rx_new_q[NP];
  logic [FW-1:0]  rx_put_q[NP], rx_get_q[NP];
  logic [10:0]    rx_len_q[NP*RX_FRAMES];
  logic [31:0]    rx_tag_q[NP*RX_FRAMES];
  logic           rx_mid_q, rx_drop_q, rx_long_q, src_v_q;
  logic [PW-1:0]  rx_pair_q;
  logic [11:0]    rx_bytes_q, rx_left_q;
  logic [3:0]     rx_need_q;
  logic           rx_done_q;
  logic [10:0]    rx_done_len_q, rx_next_q[NP];
  logic [31:0]    rx_done_tag_q;
  logic [RKW-1:0] rx_k_q;

  localparam int IW = NP * RX_FRAMES > 1 ? $clog2(NP * RX_FRAMES) : 1;

  logic [IW-1:0]  rx_done_at_q;

  function automatic logic [IW-1:0] place(input logic [PW-1:0] p, input logic [FW-1:0] i);
    return IW'(int'(p) * RX_FRAMES + int'(i));
  endfunction

  for (genvar p = 0; p < NP; p++) begin : g_want
    assign want[2*p+RXQ]  = rx_new_q[p] != '0 && !w_op_valid && !src_v_q;
    assign want[2*p+TXQ]  = tx_room;
    assign eth_rx_room[p] = rx_n_q[p] + (FW+1)'(rx_mid_q && rx_pair_q == PW'(p)) <
                            (FW+1)'(RX_FRAMES);
  end

  // A frame's pair is decided by its first beat.
  logic          rx_beat, rx_keep, rx_fits, rx_in, rx_done;
  logic [PW-1:0] rx_pair;
  logic [11:0]   rx_bytes;

  assign eth_rx_ready = 1'b1;
  assign rx_beat      = eth_rx_valid && !eth_rx_abort;
  assign rx_pair      = rx_mid_q ? rx_pair_q : PW'(eth_rx_pair);
  assign rx_keep      = rx_mid_q ? !rx_drop_q
                                 : int'(eth_rx_pair) < NP && rx_n_q[rx_pair] < (FW+1)'(RX_FRAMES);
  assign rx_bytes     = rx_bytes_q + 12'(eth_rx_bytes);
  assign rx_fits      = rx_left_q[11:BW] != '0 || rx_left_q[BW-1:0] >= eth_rx_bytes;
  assign rx_in        = rx_beat && rx_keep && !rx_long_q && rx_fits;
  assign rx_done      = rx_in && eth_rx_last && eth_rx_bytes >= BW'(rx_need_q);

  // Where in a frame the sender is, which this end's reset leaves.
  always_ff @(posedge clk) begin
    if (eth_rx_abort) rx_mid_q <= 1'b0;
    else if (rx_beat) rx_mid_q <= !eth_rx_last;
    if (!rst_n) rx_drop_q <= 1'b1;
    else if (rx_beat) rx_drop_q <= !rx_keep;
  end

  // The chain a frame goes to, and the stream of its header, tag and beats:
  // src_q, the next's, is taken once this one's last beat is read. A frame
  // dropped, its chain too short, has no stream, but its turn: a pair's
  // places come free in the order they were taken.
  typedef struct packed {
    logic [IW-1:0]  place;
    logic [PW-1:0]  pair;
    logic [RKW-1:0] words;
    logic           drop;
  } src_t;

  src_t              src_new, src_q, now_q;
  logic              now_v_q, now_free, fits, fetch, now_done, first_q;
  logic [IW-1:0]     get;
  logic [10:0]       rx_len;
  logic [RKW-1:0]    now_n_q;
  logic [31:0]       tag_q;
  logic [DATA_W-1:0] rxb_rdata;

  assign get        = place(cp, rx_get_q[cp]);
  assign rx_len     = rx_next_q[cp];
  assign fits       = chain.wlen >= 32'(rx_len);
  assign src_new    = '{place: get, pair: cp, words: RKW'((rx_len + 11'(BEAT - 1)) >> LB),
                      drop: !fits};
  assign fetch      = now_v_q && !now_q.drop && (!ws_valid || ws_ready);
  assign now_done   = now_v_q && (now_q.drop || (fetch && now_n_q == now_q.words - 1'b1));
  assign now_free   = !now_v_q || now_done;

  always_comb begin
    ws_data = rxb_rdata;
    if (first_q) begin
      ws_data[HDR_LEN*8-1:0] = {32'h0001_0000, 64'd0};
      if (TAG) ws_data[HDR_LEN*8+:32] = tag_q;
    end
  end

  localparam int RAW = IW + RKW;

  logic [RAW-1:0] rx_waddr, rx_raddr;

  assign rx_waddr = {place(rx_pair, rx_put_q[rx_pair]), rx_k_q};
  assign rx_raddr = {now_q.place, now_n_q};

  virtio_split_ram #(
      .WORDS (1 << RAW),
      .DATA_W(DATA_W),
      .OFF   (RX_OFF)
  ) u_rxb (
      .clk,
      .we     (rx_in),
      .waddr_l(rx_waddr + 1'b1),
      .waddr_h(rx_waddr),
      .wdata  ({eth_rx_data[DATA_W-8*RX_OFF-1:0], eth_rx_data[DATA_W-1-:8*RX_OFF]}),
      .re     (fetch),
      .raddr_l(rx_raddr),
      .raddr_h(rx_raddr),
      .rdata  (rxb_rdata)
  );

  assign busy = tx_n_q != '0 || tx_give_q != '0 || eth_tx_valid || r_op_valid || w_op_valid || rx_beat || rx_done_q ||
                src_v_q || now_v_q || ws_valid;

  always_ff @(posedge clk) begin
    rx_done_at_q  <= place(rx_pair, rx_put_q[rx_pair]);
    rx_done_len_q <= rx_bytes[10:0];
    rx_done_tag_q <= eth_rx_tag;
    if (rx_done_q) begin
      rx_len_q[rx_done_at_q] <= rx_done_len_q;
      rx_tag_q[rx_done_at_q] <= rx_done_tag_q;
    end
    for (int p = 0; p < NP; p++) begin
      rx_next_q[p] <= rx_len_q[place(PW'(p), rx_get_q[p])] + 11'(RX_OFF);
    end
  end

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      w_op_valid <= 1'b0;
      src_v_q    <= 1'b0;
      now_v_q    <= 1'b0;
      now_n_q    <= '0;
      ws_valid   <= 1'b0;
      rx_done_q  <= 1'b0;
      rx_long_q  <= 1'b0;
      rx_bytes_q <= '0;
      rx_left_q  <= 12'(MAX_LEN);
      rx_need_q  <= 4'(ETH_HLEN);
      rx_k_q     <= '0;
      for (int p = 0; p < NP; p++) begin
        rx_n_q[p]   <= '0;
        rx_new_q[p] <= '0;
        rx_put_q[p] <= '0;
        rx_get_q[p] <= '0;
      end
    end else begin
      rx_done_q <= rx_done;
      if (rx_beat) begin
        rx_pair_q  <= rx_pair;
        rx_bytes_q <= rx_bytes;
        rx_left_q  <= rx_left_q - 12'(eth_rx_bytes);
        rx_need_q  <= eth_rx_bytes >= BW'(rx_need_q) ? '0 : rx_need_q - eth_rx_bytes[3:0];
        if (rx_in) rx_k_q <= rx_k_q + 1'b1;
        if (!rx_fits) rx_long_q <= 1'b1;
      end
      if (eth_rx_abort || (rx_beat && eth_rx_last)) begin
        rx_long_q  <= 1'b0;
        rx_bytes_q <= '0;
        rx_left_q  <= 12'(MAX_LEN);
        rx_need_q  <= 4'(ETH_HLEN);
        rx_k_q     <= '0;
      end

      if (w_op_ready) w_op_valid <= 1'b0;
      if (rx_chain) begin
        w_op_valid <= 1'b1;
        w_op       <= '{
            at:   chain.at,
            off:  '0,
            len:  fits ? 32'(rx_len) : '0,
            fin:  1'b1,
            used: fits ? 32'(rx_len) : '0
        };
      end
      if (rx_chain) begin
        src_v_q <= 1'b1;
        src_q   <= src_new;
      end else if (now_free) begin
        src_v_q <= 1'b0;
      end

      if (now_free) begin
        now_v_q <= src_v_q;
        now_q   <= src_q;
        now_n_q <= '0;
      end else if (fetch) begin
        now_n_q <= now_n_q + 1'b1;
      end
      if (fetch) begin
        ws_valid <= 1'b1;
        first_q  <= now_n_q == '0;
        tag_q    <= rx_tag_q[now_q.place];
      end else if (ws_ready) begin
        ws_valid <= 1'b0;
      end

      for (int p = 0; p < NP; p++) begin
        logic in, got, gone;
        in   = rx_done && rx_pair == PW'(p);
        got  = rx_chain && cp == PW'(p);
        gone = now_done && now_q.pair == PW'(p);
        if (in) rx_put_q[p] <= rx_put_q[p] + FW'(RX_FRAMES > 1);
        if (got) rx_get_q[p] <= rx_get_q[p] + FW'(RX_FRAMES > 1);
        rx_new_q[p] <= rx_new_q[p] + (FW+1)'(in) - (FW+1)'(got);
        rx_n_q[p]   <= rx_n_q[p] + (FW+1)'(in) - (FW+1)'(gone);
        // Nothing of the pair is under way: what it holds goes.
        if (dev_reset[p]) begin
          rx_new_q[p] <= (FW+1)'(in);
          rx_n_q[p]   <= (FW+1)'(in);
          rx_get_q[p] <= rx_put_q[p];
        end
      end
    end
  end

endmodule
