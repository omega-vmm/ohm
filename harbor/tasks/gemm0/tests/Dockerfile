FROM ohm-harbor

COPY --from=ghcr.io/astral-sh/uv:0.12.5 /uv /usr/local/bin/
RUN UV_TOOL_DIR=/opt/uv UV_TOOL_BIN_DIR=/usr/local/bin \
    uv tool install harbor-rewardkit==0.2.4 --python /usr/bin/python3 --exclude-newer 2026-12-23

COPY . /tests/

# The chip that candidates are graded by: gemm0, with other shapes and the time
# it takes for those. As it is it scores 1, which also builds what a grade does.
RUN mkdir /grade && cp -r /opt/ohm/examples/gemm0 /grade/gemm0 && rm -rf /grade/gemm0/target \
    && cp /tests/shapes.txt /grade/gemm0/tests/ \
    && sed -i 's/^baseline = 1079150$/baseline = 1103531/' /grade/gemm0/ohm.toml \
    && /tests/compile.sh /opt/ohm/examples/gemm0 /grade/candidate \
    && ohm -C /grade/gemm0 grade --from /grade/candidate --json /tmp/score.json \
    && python3 -c 'import json; s = json.load(open("/tmp/score.json")); assert abs(s["reward"] - 1) < 1e-9, s'
