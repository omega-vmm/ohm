// gemm0's reads: which are made, and in what order, is at the top of gemm0.sv.
module fetch (
    input logic clk,
    input logic rst_n,

    input  logic start,
    input  logic stop,    // ask for no row after this one
    input  logic finish,
    output logic busy,

    // The program, once it has come.
    input logic       got,
    input logic [1:0] row,
    input logic [3:0] bursts,
    input logic [6:0] last,
    input logic [5:0] prog,

    output logic       at_prog,
    output logic       at_b,
    output logic [5:0] beat,     // of its page
    output logic [1:0] len,
    output logic       arvalid,
    input  logic       arready
);

  // A bit for each state, for the pages and all that goes by them.
  typedef enum logic [7:0] {
    IDLE    = 8'h01,
    READY   = 8'h02,  // while `pages` has the program's
    PROG    = 8'h04,
    SETTLE  = 8'h08,  // while it has the matrices'
    ROW     = 8'h10,
    COLUMNS = 8'h20,
    WAIT    = 8'h40,  // for the program
    DONE    = 8'h80
  } state_e;

  logic [7:0] state_q;
  logic first_q, over_q;
  logic [3:0] count_q;
  logic [6:0] a_q;

  assign busy = !state_q[0];
  assign at_b = state_q[5];
  always_ff @(posedge clk) at_prog <= state_q[0] || state_q[1] || state_q[2];
  assign len = {2{at_b && !over_q}};
  assign beat = at_prog ? prog : at_b ? {count_q, 2'b0} : a_q[5:0];

  // Not in the cycle after another: `pages` has the page a cycle late.
  wire taken = arvalid && arready;
  always_ff @(posedge clk)
    if (!rst_n) arvalid <= 1'b0;
    else if (arvalid) arvalid <= !arready;
    else arvalid <= state_q[2] || state_q[4] || state_q[5];

  // So what depends on the counts can be a cycle late too.
  logic row_end, b_end, a_end, got_q;
  always_ff @(posedge clk) begin
    row_end <= count_q[1:0] == (row | {2{first_q}});
    b_end <= first_q ? count_q[1:0] == 2'd3 : count_q == bursts;
    a_end <= a_q == last || stop;
    got_q <= got;
  end

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      state_q <= IDLE;
    end else begin
      unique case (1'b1)
        state_q[0]: if (start) state_q <= READY;
        state_q[1]: if (&count_q) state_q <= PROG;
        state_q[2]: if (taken) state_q <= SETTLE;
        state_q[3]: if (&count_q) state_q <= ROW;
        state_q[4]: if (taken && row_end) state_q <= COLUMNS;
        state_q[5]:
        if (taken) begin
          if (over_q) state_q <= DONE;
          else if (b_end) state_q <= first_q ? WAIT : ROW;
        end
        state_q[6]: if (got_q) state_q <= bursts == 4'd3 ? ROW : COLUMNS;
        state_q[7]: if (finish) state_q <= IDLE;
        default: ;
      endcase
    end

    unique case (1'b1)
      state_q[0]: begin
        count_q <= '0;
        a_q <= '0;
        first_q <= 1'b1;
        over_q <= 1'b0;
      end
      state_q[1], state_q[3]: count_q <= count_q + 1;
      state_q[4]:
      if (taken) begin
        count_q <= row_end ? '0 : count_q + 1;
        a_q <= a_q + 1;
        over_q <= !first_q && a_end;
      end
      state_q[5]: if (taken) count_q <= !first_q && b_end ? '0 : count_q + 1;
      state_q[6]:
      if (got_q) begin
        first_q <= 1'b0;
        a_q <= 7'(row) + 7'd1;
        if (bursts == 4'd3) count_q <= '0;
      end
      default: ;
    endcase
  end
endmodule
