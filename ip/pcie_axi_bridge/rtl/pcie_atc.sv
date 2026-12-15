// The Address Translation Cache (PCI Express Base 6.0, chapter 10) of every
// function whose ATS Enable is set: ENTRIES translations, each tagged with
// its function, that app requests on up_* take on their way to pcie_rq on
// dn_*. A miss sends a Translation Request for the page, then holds the
// request until the Translation Completion, on tc_*. A request goes
// untranslated if its function's ATS is off or its Bus Master Enable clear,
// or the translation it gets is unusable: none, Untranslated Access Only, or
// without its permission. A UR turns the function's cache off until ATS
// Enable is cleared.
//
// An Invalidate Request, on inv_*, drops the overlapping translations at
// once, and any outstanding Translation Request of its function, whose
// result then goes unused. Each function gathers the ITags it has to
// complete into one Invalidate Completion, sent once any read before it
// has completed; meanwhile the app's requests wait, so none uses a
// translation that was dropped. Invalidate Requests are taken every cycle,
// so there is no need for invalidate flow control.
module pcie_atc
  import pcie_ep_pkg::*;
#(
    parameter int ENTRIES = 4
) (
    input  logic        clk,
    input  logic        rst_n,
    input  logic [7:0]         bus,
    input  logic [MAX_FNS-1:0] ats_en,
    input  logic [MAX_FNS-1:0] bus_master,

    input  logic        up_valid,
    output logic        up_ready,
    input  fn_t         up_fn,
    input  logic        up_we,
    input  logic [63:2] up_addr,

    output logic        dn_valid,
    input  logic        dn_ready,
    output logic [63:2] dn_addr,
    output logic        dn_translated,

    output logic             hd_valid,
    input  logic             hd_ready,
    output logic [3:0][31:0] hd,
    output logic [1:0]       hd_last,

    // The Translation Completion of the outstanding Translation Request,
    // from tr_fn with TAG_TRANSLATION: its status and its entry.
    output logic        tr_pending,
    output fn_t         tr_fn,
    input  logic        tc_valid,
    input  logic [2:0]  tc_status,
    /* verilator lint_off UNUSEDSIGNAL */
    input  logic [63:0] tc_entry,

    // An Invalidate Request to inv_fn from the TA inv_ta: its ITag and the
    // range, as its payload carries it.
    input  logic        inv_valid,
    input  fn_t         inv_fn,
    input  logic [15:0] inv_ta,
    input  logic [4:0]  inv_itag,
    input  logic [63:0] inv_range,
    /* verilator lint_on UNUSEDSIGNAL */

    input  logic        rd_pending,
    output logic        busy
);

  // Page numbers, bits 63:12 of an address, and masks of their low bits.
  typedef logic [51:0] page_t;

  // The mask of a range's size: with S, the ones up to the lowest clear bit
  // of its page number.
  function automatic page_t size_mask(input page_t p, input logic s);
    return s ? p ^ (p + 52'd1) : '0;
  endfunction

  logic [ENTRIES-1:0] valid_q, read_q, write_q, untranslated_q;
  fn_t   fn_q[ENTRIES];
  page_t page_q[ENTRIES], mask_q[ENTRIES], xlat_q[ENTRIES];
  logic [$clog2(ENTRIES)-1:0] victim_q;

  logic [MAX_FNS-1:0] ur_q;
  logic [MAX_FNS-1:0][31:0] itags_q;
  logic [15:0] ta_q;

  typedef enum logic [1:0] {T_IDLE, T_SEND, T_WAIT} tr_state_t;
  tr_state_t tr_q;
  fn_t       tr_fn_q;
  page_t     tr_page_q;
  logic      stale_q, untranslated_once_q;

  page_t up_page, inv_page, inv_mask, tc_mask;
  logic  on, invalidating;
  logic [ENTRIES-1:0] hit;
  logic  usable;
  page_t xlat;

  assign up_page  = up_addr[63:12];
  assign inv_page = inv_range[63:12];
  assign inv_mask = size_mask(inv_page, inv_range[11]);
  assign tc_mask  = size_mask(tc_entry[63:12], tc_entry[11]);
  assign on       = ats_en[up_fn] && !ur_q[up_fn] && !untranslated_once_q;
  assign invalidating = itags_q != '0;

  always_comb begin
    hit    = '0;
    usable = 1'b0;
    xlat   = '0;
    for (int i = 0; i < ENTRIES; i++) begin
      hit[i] = valid_q[i] && fn_q[i] == up_fn && ((up_page ^ page_q[i]) & ~mask_q[i]) == '0;
      if (hit[i]) begin
        usable = !untranslated_q[i] && (up_we ? write_q[i] : read_q[i]);
        xlat   = xlat_q[i] | (up_page & mask_q[i]);
      end
    end
  end

  logic miss;
  assign miss = on && hit == '0 && bus_master[up_fn];

  assign dn_valid      = up_valid && !invalidating && tr_q == T_IDLE && !miss;
  assign up_ready      = dn_valid && dn_ready;
  assign dn_translated = on && usable;
  assign dn_addr       = dn_translated ? {xlat, up_addr[11:2]} : up_addr;

  // The lowest function with ITags to complete sends an Invalidate
  // Completion, once the read before it is in.
  fn_t inv_fn_sent;
  logic complete;
  always_comb begin
    inv_fn_sent = '0;
    for (int i = MAX_FNS - 1; i >= 0; i--) if (itags_q[i] != '0) inv_fn_sent = fn_t'(i);
  end
  assign complete = invalidating && !rd_pending;

  logic is64;
  assign is64 = tr_page_q[51:20] != '0;

  always_comb begin
    hd_valid = 1'b0;
    hd       = '0;
    hd_last  = 2'd3;
    if (complete) begin
      hd_valid = 1'b1;
      hd[0] = {FMT_4DW_NODATA, TYPE_MSG_ID, 24'h0};
      hd[1] = {bus, 5'h0, inv_fn_sent, 8'h00, MSG_INVALIDATE_COMPLETION};
      hd[2] = {ta_q, 13'h0, 3'd1};  // one Invalidate Completion
      hd[3] = itags_q[inv_fn_sent];
    end else if (tr_q == T_SEND) begin
      // Translation Request for one page: Page Aligned Request, and for
      // writing too.
      hd_valid = bus_master[tr_fn_q];
      hd[0] = {is64 ? FMT_4DW_NODATA : FMT_3DW_NODATA, TYPE_MEM, 12'h0,
               AT_TRANSLATION_REQUEST, 10'd2};
      hd[1] = {bus, 5'h0, tr_fn_q, TAG_TRANSLATION, 8'hff};
      hd[2] = is64 ? tr_page_q[51:20] : {tr_page_q[19:0], 12'h0};
      hd[3] = {tr_page_q[19:0], 12'h0};
      hd_last = is64 ? 2'd3 : 2'd2;
    end
  end

  assign tr_pending = tr_q == T_WAIT;
  assign tr_fn      = tr_fn_q;
  assign busy       = tr_q != T_IDLE || invalidating;

  logic cache;
  assign cache = tc_valid && tc_status == CPL_SC && !stale_q && ats_en[tr_fn_q] &&
                 tc_entry[1:0] != 2'b00;  // R or W

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      valid_q  <= '0;
      victim_q <= '0;
      ur_q     <= '0;
      itags_q  <= '0;
      ta_q     <= '0;
      tr_q     <= T_IDLE;
      stale_q  <= 1'b0;
      untranslated_once_q <= 1'b0;
    end else begin
      for (int i = 0; i < ENTRIES; i++) begin
        if (!ats_en[fn_q[i]]) valid_q[i] <= 1'b0;
        if (inv_valid && fn_q[i] == inv_fn &&
            ((page_q[i] ^ inv_page) & ~(mask_q[i] | inv_mask)) == '0) begin
          valid_q[i] <= 1'b0;
        end
      end
      for (int f = 0; f < MAX_FNS; f++) if (!ats_en[f]) ur_q[f] <= 1'b0;

      if (hd_valid && hd_ready && complete) itags_q[inv_fn_sent] <= '0;
      if (inv_valid) begin
        itags_q[inv_fn] <= (hd_valid && hd_ready && complete && inv_fn == inv_fn_sent ?
                            '0 : itags_q[inv_fn]) | 32'(1) << inv_itag;
        ta_q <= inv_ta;
        if (tr_q != T_IDLE && tr_fn_q == inv_fn) stale_q <= 1'b1;
      end

      if (up_ready) untranslated_once_q <= 1'b0;

      case (tr_q)
        T_IDLE: begin
          if (up_valid && !invalidating && miss) begin
            tr_fn_q   <= up_fn;
            tr_page_q <= up_page;
            stale_q   <= 1'b0;
            tr_q      <= T_SEND;
          end
        end
        T_SEND: begin
          if (!bus_master[tr_fn_q]) begin
            untranslated_once_q <= 1'b1;
            tr_q <= T_IDLE;
          end else if (hd_valid && hd_ready && !complete) begin
            tr_q <= T_WAIT;
          end
        end
        T_WAIT: begin
          if (tc_valid) begin
            if (cache) begin
              valid_q[victim_q]        <= 1'b1;
              fn_q[victim_q]           <= tr_fn_q;
              page_q[victim_q]         <= tr_page_q & ~tc_mask;
              mask_q[victim_q]         <= tc_mask;
              xlat_q[victim_q]         <= tc_entry[63:12] & ~tc_mask;
              read_q[victim_q]         <= tc_entry[0];
              write_q[victim_q]        <= tc_entry[1];
              untranslated_q[victim_q] <= tc_entry[2];
              victim_q <= victim_q + 1'b1;
            end else begin
              untranslated_once_q <= 1'b1;
            end
            if (tc_status != CPL_SC && tc_status != CPL_CA) ur_q[tr_fn_q] <= 1'b1;
            tr_q <= T_IDLE;
          end
        end
        default: tr_q <= T_IDLE;
      endcase
    end
  end

endmodule
